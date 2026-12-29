use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{HashMap, HashSet},
};

use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use http::HeaderMap;
use regex::{Regex, RegexBuilder};
use serde::{ser::SerializeStruct, Deserialize, Deserializer, Serialize, Serializer};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::model::{
    decode_content_encoding, normalize_content_length_records, BodyEncoding, EditableRequest,
    HeaderRecord,
};

pub const MAX_MATCH_REPLACE_RULES: usize = 500;
pub const MAX_MATCH_REPLACE_FIELD_BYTES: usize = 256 * 1024;
pub const MAX_MATCH_REPLACE_RULES_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_RULE_ANNOTATION_NOTE_BYTES: usize = 1024;
pub const MAX_RULE_ANNOTATION_NOTES_BYTES: usize = 32 * 1024;
pub const RULE_ANNOTATION_COLORS: &[&str] = &["red", "orange", "yellow", "green", "blue", "purple"];
const BODY_ANNOTATION_UNAVAILABLE: &str =
    "Rule body annotation skipped: complete text unavailable.";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchReplaceScope {
    Request,
    Response,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchReplaceTarget {
    Any,
    Path,
    HeaderName,
    HeaderValue,
    Body,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(remote = "Self")]
pub struct MatchReplaceRule {
    pub id: Uuid,
    pub enabled: bool,
    #[serde(default)]
    pub annotation_only_enabled: Option<bool>,
    #[serde(default)]
    pub annotation_note: Option<String>,
    #[serde(default)]
    pub annotation_color: Option<String>,
    pub description: String,
    pub scope: MatchReplaceScope,
    pub target: MatchReplaceTarget,
    pub search: String,
    pub replace: String,
    pub regex: bool,
    pub case_sensitive: bool,
    /// The host and a part of the path that the rule is for, as an Intercept
    /// rule has them. Empty is any.
    #[serde(default)]
    pub host_pattern: String,
    #[serde(default)]
    pub path_pattern: String,
}

// `conditional_enabled` is whether a rule with a host or a path is on: see
// where it is written.
impl<'de> Deserialize<'de> for MatchReplaceRule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Written {
            #[serde(default)]
            conditional_enabled: Option<bool>,
            #[serde(flatten, deserialize_with = "MatchReplaceRule::deserialize")]
            rule: MatchReplaceRule,
        }
        let mut written = <Written as Deserialize>::deserialize(deserializer)?;
        let rule = &mut written.rule;
        // Without its address it stays off: a version that dropped the address
        // may have written the rule.
        if written.conditional_enabled == Some(true) && rule.has_address() {
            match &mut rule.annotation_only_enabled {
                Some(on) => *on = true,
                None => rule.enabled = true,
            }
        }
        Ok(written.rule)
    }
}

// An old binary ignores the new fields. Every typed output must therefore
// leave annotation-only rules disabled for the legacy replacement engine, and
// a rule for one address off in every field that an older one reads.
impl Serialize for MatchReplaceRule {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let has_address = self.has_address();
        let mut out = serializer.serialize_struct(
            "MatchReplaceRule",
            9 + usize::from(self.annotation_only_enabled.is_some())
                + usize::from(self.annotation_note.is_some())
                + usize::from(self.annotation_color.is_some())
                + 3 * usize::from(has_address),
        )?;
        out.serialize_field("id", &self.id)?;
        out.serialize_field("enabled", &(self.replacement_enabled() && !has_address))?;
        out.serialize_field("description", &self.description)?;
        out.serialize_field("scope", &self.scope)?;
        out.serialize_field("target", &self.target)?;
        out.serialize_field("search", &self.search)?;
        out.serialize_field("replace", &self.replace)?;
        out.serialize_field("regex", &self.regex)?;
        out.serialize_field("case_sensitive", &self.case_sensitive)?;
        if let Some(enabled) = self.annotation_only_enabled {
            out.serialize_field("annotation_only_enabled", &(enabled && !has_address))?;
        }
        if let Some(note) = &self.annotation_note {
            out.serialize_field("annotation_note", note)?;
        }
        if let Some(color) = &self.annotation_color {
            out.serialize_field("annotation_color", color)?;
        }
        if has_address {
            out.serialize_field("host_pattern", &self.host_pattern)?;
            out.serialize_field("path_pattern", &self.path_pattern)?;
            out.serialize_field("conditional_enabled", &self.is_enabled())?;
        }
        out.end()
    }
}

impl MatchReplaceRule {
    pub fn is_enabled(&self) -> bool {
        self.annotation_only_enabled.unwrap_or(self.enabled)
    }

    pub fn replacement_enabled(&self) -> bool {
        self.annotation_only_enabled.is_none() && self.enabled
    }

    /// Whether it is for one host or path alone.
    pub(crate) fn has_address(&self) -> bool {
        !self.host_pattern.is_empty() || !self.path_pattern.is_empty()
    }

    fn stage(&self) -> &'static str {
        match self.scope {
            MatchReplaceScope::Request => "request",
            MatchReplaceScope::Response => "response",
        }
    }

    /// What a message says of a rule that changed it. The editor asks for no
    /// description.
    fn applied_note(&self) -> String {
        let note = format!("Replace rule applied to the {}", self.stage());
        if self.description.is_empty() {
            return note;
        }
        format!("{note}: {}", self.description)
    }

    /// A rule for header names with nothing to find adds the header written as
    /// its replacement. Kept in the fields there are, so that an older Sniper
    /// reads the rule: to it the rule does nothing.
    pub(crate) fn adds_header(&self) -> bool {
        matches!(self.target, MatchReplaceTarget::HeaderName) && self.search.is_empty()
    }

    /// The header to add. None when the message has it: what Replay sends again
    /// went through the rules before.
    fn new_header(&self, headers: &[HeaderRecord]) -> Option<HeaderRecord> {
        if !self.adds_header() {
            return None;
        }
        let (name, value) = self.replace.split_once(':')?;
        let (name, value) = (name.trim(), value.trim());
        let there = |header: &HeaderRecord| {
            header.name.eq_ignore_ascii_case(name) && header.value.trim() == value
        };
        (valid_header_name(name) && valid_header_value(value) && !headers.iter().any(there)).then(
            || HeaderRecord {
                name: name.to_string(),
                value: value.to_string(),
            },
        )
    }

    fn has_annotation(&self) -> bool {
        self.annotation_note
            .as_ref()
            .is_some_and(|note| !note.is_empty())
            || self.annotation_color.is_some()
    }

    pub(crate) fn normalize_restored_activation(&mut self) {
        if self.enabled && self.annotation_only_enabled.is_some() {
            self.enabled = false;
            self.annotation_only_enabled = Some(false);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RuleAnnotations {
    pub notes: Vec<String>,
    pub color: Option<String>,
}

#[derive(Default)]
struct AnnotationCollector {
    effects: RuleAnnotations,
    seen: HashSet<Uuid>,
    body_unavailable: bool,
    rule_did_not_run: Option<&'static str>,
    not_run_on_grpc: bool,
}

impl AnnotationCollector {
    fn observe(&mut self, rule: &MatchReplaceRule, matched: bool, body_unavailable: bool) {
        if !rule.is_enabled() || !rule.has_annotation() || rule.search.is_empty() {
            return;
        }
        if self.seen.contains(&rule.id) {
            return;
        }
        if !matched {
            self.body_unavailable |= body_unavailable;
            return;
        }
        if !self.seen.insert(rule.id) {
            return;
        }
        if let Some(note) = rule
            .annotation_note
            .as_ref()
            .filter(|note| !note.is_empty())
        {
            let stage = rule.stage();
            self.effects.notes.push(format!("Rule ({stage}): {note}"));
        }
        if let Some(color) = &rule.annotation_color {
            self.effects.color = Some(color.clone());
        }
    }

    fn finish(mut self) -> RuleAnnotations {
        if self.body_unavailable {
            self.effects
                .notes
                .push(BODY_ANNOTATION_UNAVAILABLE.to_string());
        }
        if let Some(stage) = self.rule_did_not_run {
            self.effects.notes.push(format!(
                "The {stage} body is not UTF-8 text, so a rule for the body did not run."
            ));
        }
        if self.not_run_on_grpc {
            let note = "The request is a gRPC call, so a rule for the body did not run.";
            self.effects.notes.push(note.to_string());
        }
        self.effects
    }
}

fn condition_matches_compiled(
    rule: &MatchReplaceRule,
    value: &str,
    compiled: Option<&Regex>,
) -> bool {
    if rule.search.is_empty() {
        return false;
    }
    if rule.regex || !rule.case_sensitive {
        compiled.is_some_and(|regex| regex.is_match(value))
    } else {
        value.contains(&rule.search)
    }
}

fn annotation_match(
    rule: &MatchReplaceRule,
    headers: &[HeaderRecord],
    path: Option<&str>,
    host: Option<&str>,
    body: Option<&str>,
    compiled: Option<&Regex>,
) -> (bool, bool) {
    if !rule.is_enabled() || !rule.has_annotation() || rule.search.is_empty() {
        return (false, false);
    }
    let any = matches!(rule.target, MatchReplaceTarget::Any);
    let matched = ((any || matches!(rule.target, MatchReplaceTarget::Path))
        && path.is_some_and(|value| condition_matches_compiled(rule, value, compiled)))
        || ((any || matches!(rule.target, MatchReplaceTarget::HeaderName))
            && headers
                .iter()
                .any(|header| condition_matches_compiled(rule, &header.name, compiled)))
        || ((any || matches!(rule.target, MatchReplaceTarget::HeaderValue))
            && (host.is_some_and(|value| condition_matches_compiled(rule, value, compiled))
                || headers
                    .iter()
                    .any(|header| condition_matches_compiled(rule, &header.value, compiled))))
        || ((any || matches!(rule.target, MatchReplaceTarget::Body))
            && body.is_some_and(|value| condition_matches_compiled(rule, value, compiled)));
    (
        matched,
        !matched && (any || matches!(rule.target, MatchReplaceTarget::Body)) && body.is_none(),
    )
}

fn has_content_encoding(headers: &[HeaderRecord]) -> bool {
    headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case("content-encoding"))
}

/// Only complete retained streaming text is eligible. This never changes the
/// decoder's policy or treats its opaque/raw fallback as decoded annotation text.
pub(crate) fn annotate_streamed_response(
    rules: &[MatchReplaceRule],
    headers: &HeaderMap,
    retained: &[u8],
    complete: bool,
    body_size: usize,
    max_preview: usize,
    known_bodyless: bool,
) -> RuleAnnotations {
    let has_annotation_rule = rules.iter().any(|rule| {
        rule.is_enabled()
            && rule.has_annotation()
            && !rule.search.is_empty()
            && matches!(rule.scope, MatchReplaceScope::Response)
    });
    if !has_annotation_rule {
        return RuleAnnotations::default();
    }
    let headers = header_records(headers.clone());
    let needs_body = rules.iter().any(|rule| {
        rule.is_enabled()
            && rule.has_annotation()
            && !rule.search.is_empty()
            && matches!(rule.scope, MatchReplaceScope::Response)
            && matches!(
                rule.target,
                MatchReplaceTarget::Any | MatchReplaceTarget::Body
            )
    });
    let complete = needs_body && complete && body_size == retained.len();
    let decoded = complete
        .then(|| decode_content_encoding_records(&headers, retained))
        .flatten();
    let bytes = if !complete {
        None
    } else if known_bodyless && retained.is_empty() {
        Some(retained)
    } else if has_content_encoding(&headers) {
        decoded.as_deref()
    } else {
        Some(retained)
    };
    let body = bytes
        .filter(|body| body.len() <= max_preview)
        .and_then(|body| std::str::from_utf8(body).ok());
    let mut collector = AnnotationCollector::default();
    for rule in rules
        .iter()
        .filter(|rule| matches!(rule.scope, MatchReplaceScope::Response))
    {
        let compiled = compile_rule_regex(rule);
        let (matched, unavailable) =
            annotation_match(rule, &headers, None, None, body, compiled.as_ref());
        collector.observe(rule, matched, unavailable);
    }
    collector.finish()
}

/// Whether a rule replaces in the body of responses, for which the body has to
/// be there in full.
pub(crate) fn replaces_in_response_body(rules: &[MatchReplaceRule]) -> bool {
    rules.iter().any(|rule| {
        rule.replacement_enabled()
            && !rule.search.is_empty()
            && matches!(rule.scope, MatchReplaceScope::Response)
            && matches!(
                rule.target,
                MatchReplaceTarget::Any | MatchReplaceTarget::Body
            )
    })
}

/// Applies the response rules to the headers alone, for a response whose body
/// passes as it arrives. Notes and colors are not here: they wait for the end
/// of the body, in `annotate_streamed_response`.
pub(crate) fn apply_response_header_rules(
    headers: HeaderMap,
    rules: &[MatchReplaceRule],
) -> AppliedResponse {
    let replacing = rules.iter().filter(|rule| rule.replacement_enabled());
    apply_response_rules_with_bodyless(headers, Bytes::new(), replacing.cloned().collect(), true)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MatchReplaceRulesPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    pub rules: Vec<MatchReplaceRule>,
}

#[derive(Clone, Debug)]
pub struct AppliedRequest {
    pub request: EditableRequest,
    pub notes: Vec<String>,
    pub traffic_changed: bool,
    pub annotations: RuleAnnotations,
}

#[derive(Clone, Debug)]
pub struct AppliedResponse {
    pub headers: HeaderMap,
    pub body: Bytes,
    pub notes: Vec<String>,
    pub traffic_changed: bool,
    pub annotations: RuleAnnotations,
}

pub struct MatchReplaceStore {
    rules: RwLock<Vec<MatchReplaceRule>>,
}

impl MatchReplaceStore {
    pub fn new() -> Self {
        Self::from_rules(Vec::new())
    }

    pub fn from_rules(rules: Vec<MatchReplaceRule>) -> Self {
        Self {
            rules: RwLock::new(sanitize_match_replace_rules(rules)),
        }
    }

    pub async fn snapshot(&self) -> Vec<MatchReplaceRule> {
        self.rules.read().await.clone()
    }

    pub async fn len(&self) -> usize {
        self.rules.read().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.rules.read().await.is_empty()
    }

    pub async fn replace_all(&self, rules: Vec<MatchReplaceRule>) -> Vec<MatchReplaceRule> {
        let mut current = self.rules.write().await;
        *current = sanitize_match_replace_rules(rules);
        current.clone()
    }

    /// The rules for a request to this host and path, and for its response.
    pub async fn applying_to(&self, host: &str, path: &str) -> Vec<MatchReplaceRule> {
        let rules = self.rules.read().await;
        // `/login?next=/api/me` does not go to `/api/me`. An Intercept rule still
        // reads the query, as one for `id=5` has to.
        let alone = path.split('?').next().unwrap_or(path);
        let there = |rule: &&MatchReplaceRule| {
            let part = &rule.path_pattern;
            let path = if part.contains('?') { path } else { alone };
            crate::scope::is_at(host, path, &rule.host_pattern, part)
        };
        rules.iter().filter(there).cloned().collect()
    }

    pub async fn apply_request(&self, request: EditableRequest) -> AppliedRequest {
        let rules = self.applying_to(&request.host, &request.path).await;
        apply_request_rules(request, rules)
    }

    pub async fn apply_response(&self, headers: HeaderMap, body: Bytes) -> AppliedResponse {
        let rules = self.rules.read().await.clone();
        apply_response_rules(headers, body, rules)
    }
}

impl Default for MatchReplaceStore {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sanitize_match_replace_rules(rules: Vec<MatchReplaceRule>) -> Vec<MatchReplaceRule> {
    let mut note_bytes = 0usize;
    let mut sanitized = rules
        .into_iter()
        .map(|mut rule| {
            rule.normalize_restored_activation();
            rule
        })
        .filter(valid_restored_match_replace_rule)
        .filter(|rule| {
            let bytes = rule.annotation_note.as_ref().map_or(0, String::len);
            if note_bytes.saturating_add(bytes) > MAX_RULE_ANNOTATION_NOTES_BYTES {
                return false;
            }
            note_bytes += bytes;
            true
        })
        .take(MAX_MATCH_REPLACE_RULES)
        .collect::<Vec<_>>();
    while serde_json::to_vec(&sanitized)
        .map(|bytes| bytes.len() > MAX_MATCH_REPLACE_RULES_BYTES)
        .unwrap_or(true)
    {
        if sanitized.pop().is_none() {
            break;
        }
    }
    sanitized
}

fn valid_restored_match_replace_rule(rule: &MatchReplaceRule) -> bool {
    if rule.description.len() > MAX_MATCH_REPLACE_FIELD_BYTES
        || rule.search.len() > MAX_MATCH_REPLACE_FIELD_BYTES
        || rule.replace.len() > MAX_MATCH_REPLACE_FIELD_BYTES
        || rule.host_pattern.len() > MAX_MATCH_REPLACE_FIELD_BYTES
        || rule.path_pattern.len() > MAX_MATCH_REPLACE_FIELD_BYTES
    {
        return false;
    }
    if rule.annotation_note.as_ref().is_some_and(|note| {
        note.len() > MAX_RULE_ANNOTATION_NOTE_BYTES || (!note.is_empty() && note.trim().is_empty())
    }) || rule
        .annotation_color
        .as_ref()
        .is_some_and(|color| !RULE_ANNOTATION_COLORS.contains(&color.as_str()))
    {
        return false;
    }
    !rule.regex || RegexBuilder::new(&rule.search).build().is_ok()
}

/// Whether a rule needs the body of a request.
fn reads_request_body(rules: &[MatchReplaceRule]) -> bool {
    rules.iter().any(|rule| {
        rule.is_enabled()
            && (rule.replacement_enabled() || (rule.has_annotation() && !rule.search.is_empty()))
            && matches!(rule.scope, MatchReplaceScope::Request)
            && matches!(
                rule.target,
                MatchReplaceTarget::Any | MatchReplaceTarget::Body
            )
    })
}

fn apply_request_rules(request: EditableRequest, rules: Vec<MatchReplaceRule>) -> AppliedRequest {
    let mut request = request;
    let mut notes = Vec::new();
    let mut body_changed = false;
    let mut length_changed = false;
    // Its body is frames and no text, and may still be on its way.
    let is_grpc = (request.headers.iter())
        .any(|header| is_content_type(&header.name) && is_grpc(header.value.as_bytes()));
    let body_for_rules = (!is_grpc && reads_request_body(&rules))
        .then(|| request.try_body_bytes().ok())
        .flatten();
    let decoded_body_for_rules = body_for_rules
        .as_ref()
        .and_then(|body| decode_content_encoding_records(&request.headers, body.as_ref()));
    let mut decoded_body_text_for_rules = decoded_body_for_rules
        .as_ref()
        .and_then(|decoded| std::str::from_utf8(decoded).ok())
        .map(ToOwned::to_owned);
    let mut decoded_body_changed = false;
    // A body that is not UTF-8, for the rules that can run on its bytes.
    let text_in_bytes = text_in_bytes(&request.headers, decoded_body_for_rules.is_some());
    let mut byte_body = (decoded_body_text_for_rules.is_none()
        && (decoded_body_for_rules.is_some()
            || matches!(request.body_encoding, BodyEncoding::Base64)))
    .then(|| decoded_body_for_rules.clone().or(body_for_rules))
    .flatten();
    let mut byte_body_changed = false;
    let mut body_annotation_eligible = !request.preview_truncated
        && !is_grpc
        && (!has_content_encoding(&request.headers) || decoded_body_for_rules.is_some());
    let mut annotations = AnnotationCollector::default();

    for rule in rules
        .into_iter()
        .filter(|rule| rule.is_enabled() && matches!(rule.scope, MatchReplaceScope::Request))
    {
        let compiled = compile_rule_regex(&rule);
        let body = if body_annotation_eligible {
            decoded_body_text_for_rules.as_deref().or_else(|| {
                (!has_content_encoding(&request.headers)
                    && matches!(request.body_encoding, BodyEncoding::Utf8))
                .then_some(request.body.as_str())
            })
        } else {
            None
        };
        let (mut annotation_matched, mut unavailable) = annotation_match(
            &rule,
            &request.headers,
            Some(&request.path),
            Some(&request.host),
            body,
            compiled.as_ref(),
        );
        let on_bytes = byte_body
            .as_ref()
            .and_then(|body| run_on_bytes(&rule, body, text_in_bytes, &mut annotations));
        if let Some(run) = on_bytes.as_ref().filter(|_| body_annotation_eligible) {
            annotation_matched |= run.found;
            unavailable = false;
        }
        annotations.observe(&rule, annotation_matched, unavailable);
        if !rule.replacement_enabled() {
            continue;
        }
        let mut matched = false;

        match rule.target {
            MatchReplaceTarget::Any | MatchReplaceTarget::Path => {
                if let Some(value) = replace_text_compiled(&request.path, &rule, compiled.as_ref())
                {
                    request.path = value;
                    matched = true;
                }
            }
            _ => {}
        }

        if matches!(
            rule.target,
            MatchReplaceTarget::Any | MatchReplaceTarget::HeaderName
        ) {
            if let Some(header) = rule.new_header(&request.headers) {
                length_changed |= is_content_length(&header.name);
                request.headers.push(header);
                matched = true;
            }
            for header in &mut request.headers {
                if let Some(value) = replace_text_compiled(&header.name, &rule, compiled.as_ref()) {
                    if valid_header_name(&value) {
                        // Legacy replacement keeps its frozen body representation.
                        // Do not annotate later bodies under changed encoding metadata.
                        if header.name.eq_ignore_ascii_case("content-encoding")
                            || value.eq_ignore_ascii_case("content-encoding")
                        {
                            body_annotation_eligible = false;
                        }
                        length_changed |= is_content_length(&value);
                        header.name = value;
                        matched = true;
                    }
                }
            }
        }

        if matches!(
            rule.target,
            MatchReplaceTarget::Any | MatchReplaceTarget::HeaderValue
        ) {
            // `Host` too, which is what is sent: the request goes where it went.
            for header in &mut request.headers {
                if let Some(value) = replace_text_compiled(&header.value, &rule, compiled.as_ref())
                {
                    if valid_header_value(&value) {
                        if header.name.eq_ignore_ascii_case("content-encoding") {
                            body_annotation_eligible = false;
                        }
                        header.value = value;
                        length_changed |= is_content_length(&header.name);
                        matched = true;
                    }
                }
            }
        }

        if matches!(
            rule.target,
            MatchReplaceTarget::Any | MatchReplaceTarget::Body
        ) {
            if is_grpc {
                annotations.not_run_on_grpc |= !rule.search.is_empty();
            } else if let Some(replaced) = on_bytes.and_then(|run| run.replaced) {
                byte_body = Some(replaced);
                matched = true;
                body_changed = true;
                byte_body_changed = true;
            } else if let Some(body_text) = decoded_body_text_for_rules.as_mut() {
                if let Some(value) = replace_text_compiled(body_text, &rule, compiled.as_ref()) {
                    *body_text = value;
                    matched = true;
                    body_changed = true;
                    decoded_body_changed = true;
                }
            } else if matches!(request.body_encoding, BodyEncoding::Utf8) {
                if let Some(value) = replace_text_compiled(&request.body, &rule, compiled.as_ref())
                {
                    request.body = value;
                    matched = true;
                    body_changed = true;
                }
            }
        }

        if matched {
            notes.push(rule.applied_note());
        }
    }

    if decoded_body_changed {
        if let Some(body_text) = decoded_body_text_for_rules {
            request.body = body_text;
            request.body_encoding = BodyEncoding::Utf8;
            strip_content_encoding_records(&mut request.headers);
        }
    }
    if let Some(body) = byte_body.filter(|_| byte_body_changed) {
        request.body = STANDARD.encode(body);
        request.body_encoding = BodyEncoding::Base64;
        if decoded_body_for_rules.is_some() {
            strip_content_encoding_records(&mut request.headers);
        }
    }

    // A rule that leaves the body and its length alone leaves them as written:
    // a wrong length may be what the request is about.
    if is_grpc && length_changed {
        // Nobody knows it before the call ends, and HTTP/2 does without.
        (request.headers).retain(|header| !is_content_length(&header.name));
    } else if body_changed || length_changed {
        if let Ok(body) = request.try_body_bytes() {
            normalize_content_length_records(&mut request.headers, body.len());
        }
    }

    AppliedRequest {
        request,
        traffic_changed: !notes.is_empty(),
        notes,
        annotations: annotations.finish(),
    }
}

pub(crate) fn apply_response_rules(
    headers: HeaderMap,
    body: Bytes,
    rules: Vec<MatchReplaceRule>,
) -> AppliedResponse {
    apply_response_rules_with_bodyless(headers, body, rules, false)
}

pub(crate) fn apply_response_rules_with_bodyless(
    headers: HeaderMap,
    body: Bytes,
    rules: Vec<MatchReplaceRule>,
    known_bodyless: bool,
) -> AppliedResponse {
    // Fast-path when no enabled response rules exist so raw non-UTF-8
    // (`obs-text`) header bytes are never lossily round-tripped through UTF-8.
    let has_active_response_rule = rules.iter().any(|rule| {
        rule.is_enabled()
            && matches!(rule.scope, MatchReplaceScope::Response)
            && (rule.replacement_enabled() || (rule.has_annotation() && !rule.search.is_empty()))
    });
    if !has_active_response_rule {
        return AppliedResponse {
            headers,
            body,
            traffic_changed: false,
            notes: Vec::new(),
            annotations: RuleAnnotations::default(),
        };
    }
    // Keep the original raw `HeaderMap` and per-header raw `HeaderValue` bytes
    // so non-matching rules and untouched headers never corrupt raw non-UTF-8
    // (`obs-text`) bytes even when another header or Content-Length changes.
    let original_headers = headers.clone();
    let mut raw_header_values: Vec<Option<http::header::HeaderValue>> = original_headers
        .iter()
        .map(|(_, value)| Some(value.clone()))
        .collect();
    let mut headers = header_records(headers);
    let mut body = body;
    let needs_response_body = rules.iter().any(|rule| {
        rule.is_enabled()
            && (rule.replacement_enabled() || (rule.has_annotation() && !rule.search.is_empty()))
            && matches!(rule.scope, MatchReplaceScope::Response)
            && matches!(
                rule.target,
                MatchReplaceTarget::Any | MatchReplaceTarget::Body
            )
    });
    let decoded_body_for_rules = needs_response_body
        .then(|| decode_content_encoding_records(&headers, body.as_ref()))
        .flatten();
    let mut body_for_rules = decoded_body_for_rules
        .as_ref()
        .map(|decoded| Bytes::from(decoded.clone()))
        .unwrap_or_else(|| body.clone());
    let mut notes = Vec::new();
    let mut body_changed = false;
    let mut headers_changed = false;
    let mut body_annotation_eligible = !has_content_encoding(&headers)
        || decoded_body_for_rules.is_some()
        || (known_bodyless && body.is_empty());
    let mut annotations = AnnotationCollector::default();
    let text_in_bytes = text_in_bytes(&headers, decoded_body_for_rules.is_some());

    for rule in rules
        .into_iter()
        .filter(|rule| rule.is_enabled() && matches!(rule.scope, MatchReplaceScope::Response))
    {
        let compiled = compile_rule_regex(&rule);
        let text = body_annotation_eligible
            .then(|| std::str::from_utf8(body_for_rules.as_ref()).ok())
            .flatten();
        let (mut annotation_matched, mut unavailable) =
            annotation_match(&rule, &headers, None, None, text, compiled.as_ref());
        let on_bytes = (!known_bodyless && std::str::from_utf8(body_for_rules.as_ref()).is_err())
            .then(|| {
                run_on_bytes(
                    &rule,
                    body_for_rules.as_ref(),
                    text_in_bytes,
                    &mut annotations,
                )
            })
            .flatten();
        if let Some(run) = on_bytes.as_ref().filter(|_| body_annotation_eligible) {
            annotation_matched |= run.found;
            unavailable = false;
        }
        annotations.observe(&rule, annotation_matched, unavailable);
        if !rule.replacement_enabled() {
            continue;
        }
        let mut matched = false;

        if matches!(
            rule.target,
            MatchReplaceTarget::Any | MatchReplaceTarget::HeaderName
        ) {
            if let Some(header) = rule.new_header(&headers) {
                headers.push(header);
                raw_header_values.push(None);
                headers_changed = true;
                matched = true;
            }
            for header in &mut headers {
                if let Some(value) = replace_text_compiled(&header.name, &rule, compiled.as_ref()) {
                    if valid_header_name(&value) {
                        // Legacy replacement keeps its frozen body representation.
                        // Do not annotate later bodies under changed encoding metadata.
                        if header.name.eq_ignore_ascii_case("content-encoding")
                            || value.eq_ignore_ascii_case("content-encoding")
                        {
                            body_annotation_eligible = false;
                        }
                        header.name = value;
                        headers_changed = true;
                        matched = true;
                    }
                }
            }
        }

        if matches!(
            rule.target,
            MatchReplaceTarget::Any | MatchReplaceTarget::HeaderValue
        ) {
            for (index, header) in headers.iter_mut().enumerate() {
                if let Some(value) = replace_text_compiled(&header.value, &rule, compiled.as_ref())
                {
                    if valid_header_value(&value) {
                        if header.name.eq_ignore_ascii_case("content-encoding") {
                            body_annotation_eligible = false;
                        }
                        header.value = value;
                        if let Some(raw) = raw_header_values.get_mut(index) {
                            *raw = None;
                        }
                        headers_changed = true;
                        matched = true;
                    }
                }
            }
        }

        if !known_bodyless
            && matches!(
                rule.target,
                MatchReplaceTarget::Any | MatchReplaceTarget::Body
            )
        {
            if let Some(replaced) = on_bytes.and_then(|run| run.replaced) {
                body_for_rules = Bytes::from(replaced);
                matched = true;
                body_changed = true;
            } else if let Ok(text) = std::str::from_utf8(body_for_rules.as_ref()) {
                if let Some(value) = replace_text_compiled(text, &rule, compiled.as_ref()) {
                    body_for_rules = Bytes::from(value);
                    matched = true;
                    body_changed = true;
                }
            }
        }

        if matched {
            notes.push(rule.applied_note());
        }
    }

    if body_changed {
        body = body_for_rules;
        if decoded_body_for_rules.is_some() {
            strip_content_encoding_records_with_raw(&mut headers, &mut raw_header_values);
        }
    }

    // Preserve representation Content-Length on bodyless responses (HEAD, 304)
    // when only headers changed.
    let mut normalized_headers = false;
    if body_changed || (headers_changed && !known_bodyless) {
        normalize_content_length_records_with_raw(&mut headers, &mut raw_header_values, body.len());
        normalized_headers = true;
    }

    let final_headers = if !headers_changed
        && !normalized_headers
        && !(body_changed && decoded_body_for_rules.is_some())
    {
        original_headers
    } else {
        header_map_preserving_raw(headers, raw_header_values)
    };

    AppliedResponse {
        headers: final_headers,
        body,
        traffic_changed: !notes.is_empty(),
        notes,
        annotations: annotations.finish(),
    }
}

fn decode_content_encoding_records(headers: &[HeaderRecord], body: &[u8]) -> Option<Vec<u8>> {
    decode_content_encoding(&header_map(headers.to_vec()), body)
}

fn strip_content_encoding_records(headers: &mut Vec<HeaderRecord>) {
    headers.retain(|header| !header.name.eq_ignore_ascii_case("content-encoding"));
}

fn strip_content_encoding_records_with_raw(
    headers: &mut Vec<HeaderRecord>,
    raw_values: &mut Vec<Option<http::header::HeaderValue>>,
) {
    let mut write = 0;
    for read in 0..headers.len() {
        if !headers[read].name.eq_ignore_ascii_case("content-encoding") {
            if write != read {
                headers.swap(write, read);
                raw_values.swap(write, read);
            }
            write += 1;
        }
    }
    headers.truncate(write);
    raw_values.truncate(write);
}

fn normalize_content_length_records_with_raw(
    headers: &mut [HeaderRecord],
    raw_values: &mut [Option<http::header::HeaderValue>],
    body_len: usize,
) {
    normalize_content_length_records(headers, body_len);
    for (header, raw) in headers.iter().zip(raw_values) {
        if is_content_length(&header.name) {
            *raw = None;
        }
    }
}

fn is_content_type(name: &str) -> bool {
    name.eq_ignore_ascii_case("content-type")
}

/// gRPC itself, over HTTP/2. gRPC-Web is a request and an answer like any other.
pub(crate) fn is_grpc(content_type: &[u8]) -> bool {
    (content_type.strip_prefix(b"application/grpc"))
        .is_some_and(|rest| matches!(rest.first(), None | Some(b'+' | b';' | b' ')))
}

fn is_content_length(name: &str) -> bool {
    name.eq_ignore_ascii_case("content-length")
}

fn valid_header_name(value: &str) -> bool {
    http::HeaderName::from_bytes(value.as_bytes()).is_ok()
}

fn valid_header_value(value: &str) -> bool {
    http::HeaderValue::from_str(value).is_ok()
}

const REGEX_CACHE_CAP: usize = 128;
const REGEX_CACHE_MAX_SINGLE_PATTERN_BYTES: usize = 16 * 1024;
const REGEX_CACHE_MAX_TOTAL_PATTERN_BYTES: usize = 256 * 1024;

#[derive(Default)]
struct BoundedRegexCache {
    entries: HashMap<(String, bool, bool), Regex>,
    total_pattern_bytes: usize,
}

thread_local! {
    // Thread-local cache bounded by both entry count and pattern byte budget
    // eliminates regex recompilation and mutex contention without letting
    // oversized user patterns accumulate per worker thread.
    static LOCAL_REGEX_CACHE: RefCell<BoundedRegexCache> =
        RefCell::new(BoundedRegexCache::default());
}

fn compile_rule_regex(rule: &MatchReplaceRule) -> Option<Regex> {
    if rule.search.is_empty() || (!rule.regex && rule.case_sensitive) {
        return None;
    }
    cached_regex(&rule.search, rule.regex, rule.case_sensitive).ok()
}

fn cached_regex(search: &str, is_regex: bool, case_sensitive: bool) -> Result<Regex> {
    if search.len() <= REGEX_CACHE_MAX_SINGLE_PATTERN_BYTES {
        if let Some(regex) = LOCAL_REGEX_CACHE.with(|cell| {
            cell.borrow()
                .entries
                .get(&(search.to_string(), is_regex, case_sensitive))
                .cloned()
        }) {
            return Ok(regex);
        }
    }
    let pattern = if is_regex {
        Cow::Borrowed(search)
    } else {
        Cow::Owned(regex::escape(search))
    };
    let compiled = RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .build()?;
    if search.len() <= REGEX_CACHE_MAX_SINGLE_PATTERN_BYTES {
        LOCAL_REGEX_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            if cache.entries.len() >= REGEX_CACHE_CAP
                || cache.total_pattern_bytes.saturating_add(search.len())
                    > REGEX_CACHE_MAX_TOTAL_PATTERN_BYTES
            {
                cache.entries.clear();
                cache.total_pattern_bytes = 0;
            }
            if cache
                .entries
                .insert(
                    (search.to_string(), is_regex, case_sensitive),
                    compiled.clone(),
                )
                .is_none()
            {
                cache.total_pattern_bytes = cache.total_pattern_bytes.saturating_add(search.len());
            }
        });
    }
    Ok(compiled)
}

/// `$1` is group 1 whatever follows it, as in Burp and JavaScript. The regex
/// crate reads `$1admin` as a group of that name, and puts nothing for it. The
/// longest number that has a group is taken, so `$12` can be group 1 and a 2,
/// and a number that has none is text, such as an amount.
fn numbered_groups(replace: &str, groups: usize) -> String {
    let mut out = String::with_capacity(replace.len());
    let mut rest = replace;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let group = (1..=digits).rev().find(|&len| {
            rest[..len]
                .parse()
                .is_ok_and(|number: usize| number < groups)
        });
        if let Some(len) = group {
            out.push_str(&format!("${{{}}}", &rest[..len]));
            rest = &rest[len..];
        } else if digits > 0 {
            out.push_str("$$");
        } else if let Some(after) = rest.strip_prefix('$') {
            out.push_str("$$");
            rest = after;
        } else {
            out.push('$');
        }
    }
    out.push_str(rest);
    out
}

fn replace_text_compiled(
    value: &str,
    rule: &MatchReplaceRule,
    compiled: Option<&Regex>,
) -> Option<String> {
    if rule.search.is_empty() {
        return None;
    }

    if rule.regex {
        let regex = compiled?;
        match regex.replace_all(value, numbered_groups(&rule.replace, regex.captures_len())) {
            Cow::Borrowed(_) => None,
            Cow::Owned(replaced) => (replaced != value).then_some(replaced),
        }
    } else if rule.case_sensitive {
        if !value.contains(&rule.search) {
            return None;
        }
        let replaced = value.replace(&rule.search, &rule.replace);
        (replaced != value).then_some(replaced)
    } else {
        let regex = compiled?;
        match regex.replace_all(value, regex::NoExpand(rule.replace.as_str())) {
            Cow::Borrowed(_) => None,
            Cow::Owned(replaced) => (replaced != value).then_some(replaced),
        }
    }
}

/// Whether a body that is not UTF-8 holds text by its type, as a page in EUC-KR
/// or a form with a file in it does, and then whether its bytes can be read:
/// not while they are compressed.
fn text_in_bytes(headers: &[HeaderRecord], decoded: bool) -> Option<bool> {
    let values = |name: &'static str| {
        headers
            .iter()
            .filter(move |header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value.trim().to_ascii_lowercase())
    };
    let content_type = values("content-type").next()?;
    let essence = content_type.split(';').next()?.trim();
    (crate::scanner::is_text_mime(essence)
        || matches!(
            essence,
            "application/x-www-form-urlencoded" | "multipart/form-data"
        ))
    .then(|| decoded || values("content-encoding").all(|coding| coding == "identity"))
}

struct BytesRun {
    found: bool,
    replaced: Option<Vec<u8>>,
}

/// Runs a rule that is plain ASCII on the bytes of a body that is not UTF-8, so
/// that every byte it does not match stays. None when it did not run; the row
/// then says so if the body holds text.
fn run_on_bytes(
    rule: &MatchReplaceRule,
    body: &[u8],
    text_in_bytes: Option<bool>,
    annotations: &mut AnnotationCollector,
) -> Option<BytesRun> {
    if !rule.replacement_enabled()
        || rule.search.is_empty()
        || !matches!(
            rule.target,
            MatchReplaceTarget::Any | MatchReplaceTarget::Body
        )
    {
        return None;
    }
    // A letter of UTF-16 is two bytes, so a replacement would shift the rest.
    let utf16 = [b"\xff\xfe", b"\xfe\xff"]
        .iter()
        .any(|mark| body.starts_with(*mark));
    let runs = text_in_bytes? && !utf16 && rule.search.is_ascii() && rule.replace.is_ascii();
    let run = runs.then(|| replace_bytes(body, rule)).flatten();
    if run.is_none() {
        annotations.rule_did_not_run = Some(rule.stage());
    }
    run
}

/// None for a pattern that needs Unicode, such as `\p{L}`.
fn replace_bytes(body: &[u8], rule: &MatchReplaceRule) -> Option<BytesRun> {
    let pattern = if rule.regex {
        Cow::Borrowed(rule.search.as_str())
    } else {
        Cow::Owned(regex::escape(&rule.search))
    };
    let regex = regex::bytes::RegexBuilder::new(&pattern)
        .case_insensitive(!rule.case_sensitive)
        .unicode(false)
        .build()
        .ok()?;
    let replaced = if rule.regex {
        let replace = numbered_groups(&rule.replace, regex.captures_len());
        regex.replace_all(body, replace.as_bytes())
    } else {
        regex.replace_all(body, regex::bytes::NoExpand(rule.replace.as_bytes()))
    };
    Some(match replaced {
        Cow::Borrowed(_) => BytesRun {
            found: false,
            replaced: None,
        },
        Cow::Owned(replaced) => BytesRun {
            found: true,
            replaced: (replaced != body).then_some(replaced),
        },
    })
}

fn header_records(headers: HeaderMap) -> Vec<HeaderRecord> {
    headers
        .iter()
        .map(|(name, value)| HeaderRecord {
            name: name.as_str().to_string(),
            value: String::from_utf8_lossy(value.as_bytes()).into_owned(),
        })
        .collect()
}

pub(crate) fn header_map(headers: Vec<HeaderRecord>) -> HeaderMap {
    let mut map = HeaderMap::new();
    for header in headers {
        if let (Ok(name), Ok(value)) = (
            http::HeaderName::from_bytes(header.name.as_bytes()),
            http::HeaderValue::from_str(&header.value),
        ) {
            map.append(name, value);
        }
    }
    map
}

fn header_map_preserving_raw(
    headers: Vec<HeaderRecord>,
    raw_values: Vec<Option<http::header::HeaderValue>>,
) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (header, raw) in headers.into_iter().zip(raw_values.into_iter()) {
        let Ok(name) = http::HeaderName::from_bytes(header.name.as_bytes()) else {
            continue;
        };
        let value = match raw {
            Some(raw_value) => raw_value,
            None => match http::HeaderValue::from_str(&header.value) {
                Ok(parsed) => parsed,
                Err(_) => continue,
            },
        };
        map.append(name, value);
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{
        write::{GzEncoder, ZlibEncoder},
        Compression,
    };
    use std::io::Write;

    fn annotation_rule(scope: MatchReplaceScope, target: MatchReplaceTarget) -> MatchReplaceRule {
        MatchReplaceRule {
            id: Uuid::new_v4(),
            enabled: false,
            annotation_only_enabled: Some(true),
            annotation_note: Some("flag 탐지".into()),
            annotation_color: Some("yellow".into()),
            description: "must not leak this description".into(),
            scope,
            target,
            search: "flag".into(),
            replace: "changed".into(),
            regex: false,
            case_sensitive: true,
            host_pattern: String::new(),
            path_pattern: String::new(),
        }
    }

    fn replacing_rule(scope: MatchReplaceScope, search: &str, replace: &str) -> MatchReplaceRule {
        MatchReplaceRule {
            enabled: true,
            annotation_only_enabled: None,
            annotation_note: None,
            annotation_color: None,
            description: "a rule".into(),
            search: search.into(),
            replace: replace.into(),
            ..annotation_rule(scope, MatchReplaceTarget::Body)
        }
    }

    #[test]
    fn a_numbered_group_ends_at_its_number() {
        let replaced = |search: &str, replace: &str, value: &str| {
            let rule = MatchReplaceRule {
                regex: true,
                ..replacing_rule(MatchReplaceScope::Request, search, replace)
            };
            replace_text_compiled(value, &rule, compile_rule_regex(&rule).as_ref()).unwrap()
        };
        for (search, replace, expected) in [
            ("(role=)user", "$1admin", "role=admin"),
            ("(role=)user", "$1_admin", "role=_admin"),
            // One group: `$12` is that group and a 2.
            ("(role=)user", "$12", "role=2"),
            ("(r)(o)(l)(e)(=)(u)(s)(e)(r)|(-)|(-)|(-)", "$1$12", "r"),
            // No such group: an amount stays an amount.
            ("role=user", "$5 or $10", "$5 or $10"),
            ("(role=)user", "$2$1x", "$2role=x"),
            ("(role=)user", "$0s", "role=users"),
            ("(role=)user", "${1}admin", "role=admin"),
            ("(role=)user", "$$1", "$1"),
            ("(role=)user", "$$$1a", "$role=a"),
            ("(?<key>role=)user", "$key-1", "role=-1"),
            ("(?<key>role=)user", "$keys", ""),
            ("(role=)user", "$", "$"),
        ] {
            assert_eq!(
                replaced(search, replace, "role=user"),
                expected,
                "{search} {replace}"
            );
        }
    }

    #[test]
    fn a_plain_ascii_rule_runs_on_the_bytes_of_a_page_that_is_not_utf8() {
        let rule = |search: &str, replace: &str| {
            replacing_rule(MatchReplaceScope::Response, search, replace)
        };
        let page = |content_type: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("content-type", content_type.parse().unwrap());
            headers
        };
        let euc_kr = page("text/html; charset=euc-kr");
        let body = b"<b>\xc8\xab\xb1\xe6\xb5\xbf</b> role=user \xb0\xa1\xff";
        let changed = b"<b>\xc8\xab\xb1\xe6\xb5\xbf</b> role=admin \xb0\xa1\xff";
        for rule in [
            rule("role=user", "role=admin"),
            MatchReplaceRule {
                case_sensitive: false,
                ..rule("ROLE=User", "role=admin")
            },
            MatchReplaceRule {
                regex: true,
                ..rule(r"(role=)\w+", "$1admin")
            },
            MatchReplaceRule {
                target: MatchReplaceTarget::Any,
                ..rule("user", "admin")
            },
        ] {
            let mut headers = euc_kr.clone();
            headers.insert("content-length", body.len().into());
            let applied = apply_response_rules(headers, Bytes::from_static(body), vec![rule]);
            assert_eq!(applied.body, changed.as_slice());
            assert_eq!(
                applied.headers["content-length"],
                changed.len().to_string().as_str()
            );
            assert!(applied.traffic_changed);
            assert_eq!(applied.notes.len(), 1);
            assert!(applied.annotations.notes.is_empty());
        }

        // `\w` is a letter of ASCII: a name of two-byte letters is not cut.
        let cut = MatchReplaceRule {
            regex: true,
            ..rule(r"<b>\w+", "<b>x")
        };
        let applied = apply_response_rules(euc_kr.clone(), Bytes::from_static(body), vec![cut]);
        assert_eq!(applied.body, body.as_slice());
        // The rule ran and found nothing, as on any page.
        assert!(!applied.traffic_changed);
        assert!(applied.annotations.notes.is_empty());

        // Compressed, it is changed decoded, as a page in UTF-8 is.
        let mut headers = euc_kr.clone();
        headers.insert("content-encoding", "gzip".parse().unwrap());
        let applied = apply_response_rules(
            headers,
            Bytes::from(gzip(body)),
            vec![rule("role=user", "role=admin")],
        );
        assert_eq!(applied.body, changed.as_slice());
        assert!(!applied.headers.contains_key("content-encoding"));

        // A rule's note says what the row's other note says: it matched.
        let noted = MatchReplaceRule {
            annotation_note: Some("seen".into()),
            ..rule("role=user", "role=admin")
        };
        let absent = MatchReplaceRule {
            id: Uuid::new_v4(),
            search: "absent".into(),
            ..noted.clone()
        };
        let applied = apply_response_rules(
            euc_kr.clone(),
            Bytes::from_static(body),
            vec![noted, absent],
        );
        assert_eq!(applied.annotations.notes, ["Rule (response): seen"]);
    }

    #[test]
    fn a_rule_that_cannot_run_on_a_body_that_is_not_utf8_leaves_a_note() {
        let ascii = || replacing_rule(MatchReplaceScope::Response, "a", "bb");
        let note = "The response body is not UTF-8 text, so a rule for the body did not run.";
        let utf16 = b"\xff\xfea\0b\0".as_slice();
        for (content_type, encoding, body, rule, expected) in [
            (
                "text/html",
                None,
                b"a\xb0\xa1".as_slice(),
                replacing_rule(MatchReplaceScope::Response, "가", "b"),
                Some(note),
            ),
            (
                "application/json",
                None,
                b"a\xb0\xa1",
                replacing_rule(MatchReplaceScope::Response, "a", "가"),
                Some(note),
            ),
            // The bytes are not those of the text.
            ("text/html", Some("x-own"), b"a\xff", ascii(), Some(note)),
            (
                "text/plain; charset=utf-16",
                None,
                utf16,
                ascii(),
                Some(note),
            ),
            // No rule for the body was going to meet these.
            ("image/png", None, b"a\xff", ascii(), None),
            ("application/grpc+json", None, b"a\xff", ascii(), None),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert("content-type", content_type.parse().unwrap());
            if let Some(encoding) = encoding {
                headers.insert("content-encoding", encoding.parse().unwrap());
            }
            let applied = apply_response_rules(
                headers.clone(),
                Bytes::copy_from_slice(body),
                vec![rule.clone(), rule],
            );
            assert_eq!(applied.body, body, "{content_type}");
            assert_eq!(applied.headers, headers);
            assert!(!applied.traffic_changed);
            assert_eq!(
                applied.annotations.notes,
                expected.into_iter().collect::<Vec<_>>(),
                "{content_type}"
            );
        }
    }

    #[test]
    fn a_plain_ascii_rule_changes_a_field_of_a_form_with_a_file_in_it() {
        let form = |role: &str| {
            [
                b"--x\r\nContent-Disposition: form-data; name=\"role\"\r\n\r\n".as_slice(),
                role.as_bytes(),
                b"\r\n--x\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a.png\"\r\n\r\n",
                b"\x89PNG\r\n\x1a\n\0\xff\xfe\r\n--x--\r\n",
            ]
            .concat()
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-type",
            "multipart/form-data; boundary=x".parse().unwrap(),
        );
        headers.insert("content-length", form("user").len().into());
        let request = |headers: &HeaderMap, body: &[u8]| {
            EditableRequest::from_headers_and_body(
                "https",
                "example.com",
                "POST",
                "/",
                headers,
                body,
            )
        };
        let rule = replacing_rule(MatchReplaceScope::Request, "user", "admin");
        let applied = apply_request_rules(request(&headers, &form("user")), vec![rule.clone()]);
        assert_eq!(applied.request.body_bytes(), form("admin"));
        assert!(applied.traffic_changed);
        assert!(applied.annotations.notes.is_empty());
        let length = form("admin").len().to_string();
        assert!(applied
            .request
            .headers
            .iter()
            .any(|header| header.name.eq_ignore_ascii_case("content-length")
                && header.value == length));

        // From Replay the body can still be compressed.
        let mut compressed = request(&headers, &gzip(&form("user")));
        compressed.headers.push(HeaderRecord {
            name: "Content-Encoding".into(),
            value: "gzip".into(),
        });
        let applied = apply_request_rules(compressed, vec![rule]);
        assert_eq!(applied.request.body_bytes(), form("admin"));
        assert!(!has_content_encoding(&applied.request.headers));

        let unread = replacing_rule(MatchReplaceScope::Request, "가", "b");
        let before = request(&headers, &form("user"));
        let applied = apply_request_rules(before.clone(), vec![unread]);
        assert_eq!(applied.request.body, before.body);
        assert_eq!(applied.request.headers, before.headers);
        assert!(!applied.traffic_changed);
        assert_eq!(
            applied.annotations.notes,
            ["The request body is not UTF-8 text, so a rule for the body did not run."]
        );
    }

    #[test]
    fn a_header_name_rule_with_nothing_to_find_adds_its_header_once() {
        let rule = |scope, replace: &str| MatchReplaceRule {
            enabled: true,
            annotation_only_enabled: None,
            annotation_note: None,
            annotation_color: None,
            search: String::new(),
            replace: replace.into(),
            ..annotation_rule(scope, MatchReplaceTarget::HeaderName)
        };
        let request: EditableRequest = serde_json::from_value(serde_json::json!({
            "scheme": "https", "host": "example.com", "method": "POST", "path": "/",
            "headers": [{"name": "Host", "value": "example.com"}],
            "body": "hello", "body_encoding": "utf8", "preview_truncated": false
        }))
        .unwrap();
        let add = |request, replace: &str| {
            apply_request_rules(request, vec![rule(MatchReplaceScope::Request, replace)])
        };

        let applied = add(request.clone(), "X-Test:  a: b ");
        let last = applied.request.headers.last().unwrap();
        assert_eq!(
            (last.name.as_str(), last.value.as_str()),
            ("X-Test", "a: b")
        );
        assert!(applied.traffic_changed);
        // A send from Replay goes through the rules again.
        let again = add(applied.request.clone(), "x-test: a: b");
        assert_eq!(again.request.headers.len(), applied.request.headers.len());
        assert!(!again.traffic_changed);
        for text in ["", "X-Test", ": a", "X Test: a", "X-Test: a\r\nX-Two: b"] {
            let applied = add(request.clone(), text);
            assert_eq!(applied.request.headers.len(), 1, "{text:?}");
            assert!(!applied.traffic_changed);
        }

        let mut headers = HeaderMap::new();
        headers.insert("x-raw", http::HeaderValue::from_bytes(b"\xff").unwrap());
        let applied =
            apply_response_header_rules(headers, &[rule(MatchReplaceScope::Response, "X-Test: 1")]);
        assert_eq!(applied.headers["x-test"], "1");
        assert_eq!(applied.headers["x-raw"].as_bytes(), b"\xff");
    }

    // The editor asks for no description, so each row that a rule of the window
    // changed had a note that stopped at its colon.
    #[test]
    fn the_note_of_a_rule_without_a_description_ends_there() {
        for (description, more) in [("", ""), ("Swap the body", ": Swap the body")] {
            let rule = |scope| MatchReplaceRule {
                description: description.into(),
                ..replacing_rule(scope, "hello", "bye")
            };
            let request: EditableRequest = serde_json::from_value(serde_json::json!({
                "scheme": "https", "host": "example.com", "method": "POST", "path": "/",
                "headers": [], "body": "hello", "body_encoding": "utf8", "preview_truncated": false
            }))
            .unwrap();
            let request = apply_request_rules(request, vec![rule(MatchReplaceScope::Request)]);
            let response = apply_response_rules(
                HeaderMap::new(),
                Bytes::from_static(b"hello"),
                vec![rule(MatchReplaceScope::Response)],
            );
            let said = |stage| [format!("Replace rule applied to the {stage}{more}")];
            assert_eq!(request.notes, said("request"));
            assert_eq!(response.notes, said("response"));
        }
    }

    // Exact pre-feature fields: unknown action fields are discarded by old typed clients.
    #[derive(Serialize, Deserialize)]
    struct LegacyRule {
        id: Uuid,
        enabled: bool,
        description: String,
        scope: MatchReplaceScope,
        target: MatchReplaceTarget,
        search: String,
        replace: String,
        regex: bool,
        case_sensitive: bool,
    }

    #[test]
    fn annotation_only_serialization_is_safe_through_legacy_typed_clients() {
        for active in [false, true] {
            let mut rule = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Body);
            rule.annotation_only_enabled = Some(active);
            for contradictory in [false, true] {
                rule.enabled = contradictory;
                let wire = serde_json::to_value(&rule).unwrap();
                assert_eq!(wire["enabled"], false);
                assert_eq!(wire["annotation_only_enabled"], active);
                let legacy: LegacyRule = serde_json::from_value(wire).unwrap();
                assert!(!legacy.enabled);
                let restored: MatchReplaceRule =
                    serde_json::from_value(serde_json::to_value(legacy).unwrap()).unwrap();
                assert!(!restored.is_enabled());
                assert_eq!(restored.annotation_only_enabled, None);
            }
        }
        let mut rule = annotation_rule(MatchReplaceScope::Request, MatchReplaceTarget::Body);
        rule.annotation_only_enabled = None;
        rule.enabled = true;
        let wire = serde_json::to_value(&rule).unwrap();
        assert!(wire.get("annotation_only_enabled").is_none());
        let legacy: LegacyRule = serde_json::from_value(wire).unwrap();
        assert!(legacy.enabled);
    }

    // What a version with annotation-only rules knew, and no condition.
    #[derive(Serialize, Deserialize)]
    struct RuleWithoutCondition {
        #[serde(flatten)]
        rule: LegacyRule,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotation_only_enabled: Option<bool>,
        #[serde(default)]
        annotation_note: Option<String>,
    }

    // Either would run the rule on every site of the session.
    #[test]
    fn a_rule_for_one_address_is_off_for_a_version_that_does_not_know_addresses() {
        let place = (
            MatchReplaceScope::Response,
            "\"is_admin\":false",
            "\"is_admin\":true",
        );
        let replacing = replacing_rule(place.0, place.1, place.2);
        let annotating = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Body);
        for (rule, host, path) in [
            (&replacing, "shop.example.com", "/api/me"),
            (&replacing, "", "/api/me"),
            (&annotating, "*.example.com", ""),
        ] {
            for on in [true, false] {
                let mut rule = MatchReplaceRule {
                    host_pattern: host.into(),
                    path_pattern: path.into(),
                    ..rule.clone()
                };
                match &mut rule.annotation_only_enabled {
                    Some(enabled) => *enabled = on,
                    None => rule.enabled = on,
                }
                let saved = serde_json::to_string(&vec![&rule]).unwrap();

                let old: Vec<LegacyRule> = serde_json::from_str(&saved).unwrap();
                assert!(!old[0].enabled, "{saved}");
                let old: Vec<RuleWithoutCondition> = serde_json::from_str(&saved).unwrap();
                assert!(!old[0].rule.enabled, "{saved}");
                assert_ne!(old[0].annotation_only_enabled, Some(true), "{saved}");
                // It saves what it knew, and the address is gone: off as well.
                let again = serde_json::to_string(&old).unwrap();
                let again: Vec<MatchReplaceRule> = serde_json::from_str(&again).unwrap();
                assert!(!again[0].is_enabled(), "{saved}");

                let read: Vec<MatchReplaceRule> = serde_json::from_str(&saved).unwrap();
                let read = &sanitize_match_replace_rules(read)[0];
                assert_eq!(read.is_enabled(), on, "{saved}");
                assert_eq!(read.replacement_enabled(), rule.replacement_enabled());
                assert_eq!(read.annotation_only_enabled, rule.annotation_only_enabled);
                assert_eq!((&*read.host_pattern, &*read.path_pattern), (host, path));
            }
        }
        // A writer that says `enabled` means it.
        let mut written = serde_json::to_value(&replacing).unwrap();
        written["host_pattern"] = "shop.example.com".into();
        let read: MatchReplaceRule = serde_json::from_value(written).unwrap();
        assert!(read.replacement_enabled());
    }

    #[tokio::test]
    async fn a_rule_is_for_the_requests_of_its_host_and_path() {
        for (host, path, there) in [
            ("", "", true),
            ("shop.example.com", "/api/me", true),
            ("*.example.com", "", true),
            ("", "/api/", true),
            ("shop.example.com", "/api/orders", false),
            ("stats.example.org", "/api/me", false),
            ("example.com", "", false),
            // The query is not the path, unless the rule names a part of it.
            ("", "/login", false),
            ("", "me?full=1", true),
        ] {
            let mut rule = replacing_rule(MatchReplaceScope::Request, "old", "new");
            (rule.host_pattern, rule.path_pattern) = (host.into(), path.into());
            let store = MatchReplaceStore::from_rules(vec![rule]);
            let rules = store
                .applying_to("shop.example.com:8443", "/api/me?full=1&next=/login")
                .await;
            assert_eq!(rules.len(), usize::from(there), "{host} {path}");
        }
    }

    #[test]
    fn restored_annotation_activation_disables_only_raw_contradictions() {
        for active in [false, true] {
            let mut canonical =
                annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Body);
            canonical.annotation_only_enabled = Some(active);
            let mut raw = serde_json::to_value(&canonical).unwrap();
            raw["enabled"] = true.into();
            let contradiction: MatchReplaceRule = serde_json::from_value(raw).unwrap();
            assert!(contradiction.enabled);
            let restored = sanitize_match_replace_rules(vec![contradiction]);
            assert_eq!(restored[0].annotation_only_enabled, Some(false));
            assert!(!restored[0].enabled);
            let valid = sanitize_match_replace_rules(vec![canonical]);
            assert_eq!(valid[0].is_enabled(), active);
        }
    }

    #[test]
    fn annotation_only_and_noop_matches_do_not_modify_traffic() {
        let rule = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Any);
        let mut headers = HeaderMap::new();
        headers.insert("x-flag", "flag".parse().unwrap());
        headers.insert("content-length", "4".parse().unwrap());
        let applied = apply_response_rules(
            headers.clone(),
            Bytes::from_static(b"flag"),
            vec![rule.clone()],
        );
        assert_eq!(applied.headers, headers);
        assert_eq!(applied.body, Bytes::from_static(b"flag"));
        assert!(!applied.traffic_changed);
        assert!(applied.notes.is_empty());
        assert_eq!(applied.annotations.notes, ["Rule (response): flag 탐지"]);
        assert_eq!(applied.annotations.color.as_deref(), Some("yellow"));
        assert!(!replaces_in_response_body(&[rule.clone()]));
        let mut noop = rule;
        noop.annotation_only_enabled = None;
        noop.enabled = true;
        noop.replace = noop.search.clone();
        let applied = apply_response_rules(headers, Bytes::from_static(b"flag"), vec![noop]);
        assert!(!applied.traffic_changed);
        assert_eq!(applied.annotations.notes.len(), 1);
    }

    #[test]
    fn annotation_match_is_independent_of_invalid_replacement_and_inert_actions() {
        let mut rule = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::HeaderName);
        rule.annotation_only_enabled = None;
        rule.enabled = true;
        rule.replace = "invalid header name".into();
        let mut headers = HeaderMap::new();
        headers.insert("flag", "value".parse().unwrap());
        let applied = apply_response_rules(headers.clone(), Bytes::new(), vec![rule.clone()]);
        assert!(!applied.traffic_changed);
        assert_eq!(applied.headers, headers);
        assert_eq!(applied.annotations.color.as_deref(), Some("yellow"));
        rule.annotation_only_enabled = Some(true);
        rule.enabled = false;
        rule.target = MatchReplaceTarget::Body;
        rule.annotation_note = None;
        rule.annotation_color = None;
        let inert = annotate_streamed_response(&[rule.clone()], &headers, b"", false, 0, 1, false);
        assert!(inert.notes.is_empty() && inert.color.is_none());
        rule.annotation_note = Some("literal".into());
        rule.search.clear();
        let empty_search = annotate_streamed_response(&[rule], &headers, b"", false, 0, 1, false);
        assert!(empty_search.notes.is_empty() && empty_search.color.is_none());
    }

    #[test]
    fn annotation_effects_resolve_snapshot_order_and_first_matching_duplicate() {
        let body = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Body);
        let mut header =
            annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::HeaderValue);
        header.annotation_color = Some("blue".into());
        let mut headers = HeaderMap::new();
        headers.insert("x-test", "flag".parse().unwrap());
        for (rules, color) in [
            (vec![body.clone(), header.clone()], "blue"),
            (vec![header.clone(), body.clone()], "yellow"),
        ] {
            let buffered =
                apply_response_rules(headers.clone(), Bytes::from_static(b"flag"), rules.clone());
            let streamed =
                annotate_streamed_response(&rules, &headers, b"flag", true, 4, 16, false);
            assert_eq!(buffered.annotations.color.as_deref(), Some(color));
            assert_eq!(streamed.color, buffered.annotations.color);
            assert_eq!(streamed.notes, buffered.annotations.notes);
        }
        header.id = body.id;
        let effects =
            annotate_streamed_response(&[body, header], &headers, b"flag", true, 4, 16, false);
        assert_eq!(effects.notes.len(), 1);
        assert_eq!(effects.color.as_deref(), Some("yellow"));
    }

    #[test]
    fn incomplete_streams_and_opaque_encoding_do_not_match_body_prefix() {
        let mut rule = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Body);
        rule.regex = true;
        rule.search = "flag$".into();
        let headers = HeaderMap::new();
        for (complete, size, limit) in [(false, 4, 16), (true, 5, 16), (true, 4, 3)] {
            let effects = annotate_streamed_response(
                &[rule.clone()],
                &headers,
                b"flag",
                complete,
                size,
                limit,
                false,
            );
            assert_eq!(effects.color, None);
            assert_eq!(effects.notes, [BODY_ANNOTATION_UNAVAILABLE]);
        }
        let mut opaque = HeaderMap::new();
        opaque.insert("content-encoding", "unsupported".parse().unwrap());
        let effects = apply_response_rules(
            opaque.clone(),
            Bytes::from_static(b"flag"),
            vec![rule.clone()],
        );
        assert_eq!(effects.annotations.color, None);
        assert_eq!(effects.headers, opaque);
        assert_eq!(effects.body, Bytes::from_static(b"flag"));
        assert!(!effects.traffic_changed);
        let complete = annotate_streamed_response(&[rule], &headers, b"flag", true, 4, 16, false);
        assert_eq!(complete.color.as_deref(), Some("yellow"));
    }

    #[test]
    fn invalid_utf8_body_annotations_are_unavailable_but_any_header_matches_remain_valid() {
        let body = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Body);
        let mut any = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Any);
        any.annotation_note = Some("header match".into());
        any.annotation_color = Some("blue".into());
        let mut headers = HeaderMap::new();
        headers.insert("x-test", "flag".parse().unwrap());
        for (rules, expected_notes, expected_color) in [
            (vec![body.clone()], vec![BODY_ANNOTATION_UNAVAILABLE], None),
            (
                vec![any.clone()],
                vec!["Rule (response): header match"],
                Some("blue"),
            ),
            (
                vec![body, any],
                vec!["Rule (response): header match", BODY_ANNOTATION_UNAVAILABLE],
                Some("blue"),
            ),
        ] {
            let streamed =
                annotate_streamed_response(&rules, &headers, b"flag\xff", true, 5, 16, false);
            let buffered =
                apply_response_rules(headers.clone(), Bytes::from_static(b"flag\xff"), rules);
            assert_eq!(streamed.notes, expected_notes);
            assert_eq!(streamed.color.as_deref(), expected_color);
            assert_eq!(buffered.annotations.notes, streamed.notes);
            assert_eq!(buffered.annotations.color, streamed.color);
            assert_eq!(buffered.headers, headers);
            assert_eq!(buffered.body, Bytes::from_static(b"flag\xff"));
            assert!(!buffered.traffic_changed);
            assert!(buffered.notes.is_empty());
        }
    }

    #[test]
    fn known_bodyless_is_distinct_from_failed_empty_encoded_body() {
        let mut rule = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Body);
        rule.search = "^$".into();
        rule.regex = true;
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "gzip".parse().unwrap());
        for bodyless in [false, true] {
            let streamed =
                annotate_streamed_response(&[rule.clone()], &headers, b"", true, 0, 16, bodyless);
            let buffered = apply_response_rules_with_bodyless(
                headers.clone(),
                Bytes::new(),
                vec![rule.clone()],
                bodyless,
            );
            assert_eq!(streamed.color.is_some(), bodyless);
            assert_eq!(buffered.annotations.color, streamed.color);
            assert!(!buffered.traffic_changed);
            assert_eq!(buffered.headers, headers);
        }
    }

    #[test]
    fn duplicate_after_known_match_does_not_add_irrelevant_coverage_note() {
        let header = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::HeaderValue);
        let mut body = header.clone();
        body.target = MatchReplaceTarget::Body;
        let mut headers = HeaderMap::new();
        headers.insert("x-test", "flag".parse().unwrap());
        let effects = annotate_streamed_response(
            &[header.clone(), body.clone()],
            &headers,
            b"",
            false,
            0,
            16,
            false,
        );
        assert_eq!(effects.notes, ["Rule (response): flag 탐지"]);
        let uncertain_first =
            annotate_streamed_response(&[body, header], &headers, b"", false, 0, 16, false);
        assert_eq!(uncertain_first.notes.len(), 2);
        assert_eq!(uncertain_first.notes[1], BODY_ANNOTATION_UNAVAILABLE);
    }

    #[test]
    fn accepted_encoding_metadata_edits_retire_only_later_body_annotations() {
        for (name, value, target, search, replacement, expected_match) in [
            (
                "x-encoding",
                "opaque",
                MatchReplaceTarget::HeaderName,
                "x-encoding",
                "content-encoding",
                false,
            ),
            (
                "content-encoding",
                "opaque",
                MatchReplaceTarget::HeaderName,
                "content-encoding",
                "x-encoding",
                false,
            ),
            (
                "content-encoding",
                "opaque",
                MatchReplaceTarget::HeaderValue,
                "opaque",
                "gzip",
                false,
            ),
            (
                "x-encoding",
                "opaque",
                MatchReplaceTarget::HeaderName,
                "x-encoding",
                "x-encoding",
                true,
            ),
            (
                "x-encoding",
                "opaque",
                MatchReplaceTarget::HeaderName,
                "x-encoding",
                "invalid name",
                true,
            ),
        ] {
            let mut replacement_rule = annotation_rule(MatchReplaceScope::Response, target);
            replacement_rule.annotation_only_enabled = None;
            replacement_rule.enabled = true;
            replacement_rule.annotation_note = None;
            replacement_rule.annotation_color = None;
            replacement_rule.search = search.into();
            replacement_rule.replace = replacement.into();
            let annotation = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Body);
            let mut headers = HeaderMap::new();
            headers.insert(name, value.parse().unwrap());
            let applied = apply_response_rules(
                headers.clone(),
                Bytes::from_static(b"flag"),
                vec![replacement_rule.clone(), annotation.clone()],
            );
            assert_eq!(applied.annotations.color.is_some(), expected_match);
            assert_eq!(applied.body, Bytes::from_static(b"flag"));
            assert_eq!(
                applied
                    .annotations
                    .notes
                    .iter()
                    .any(|note| note == BODY_ANNOTATION_UNAVAILABLE),
                !expected_match
            );
            let request = EditableRequest {
                scheme: "https".into(),
                host: "example.com".into(),
                method: "POST".into(),
                path: "/".into(),
                headers: header_records(headers),
                body: "flag".into(),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            };
            replacement_rule.scope = MatchReplaceScope::Request;
            let mut annotation = annotation;
            annotation.scope = MatchReplaceScope::Request;
            let applied = apply_request_rules(request, vec![replacement_rule, annotation]);
            assert_eq!(applied.annotations.color.is_some(), expected_match);
            assert_eq!(applied.request.body, "flag");
        }
    }

    #[test]
    fn annotation_note_restore_limits_are_bytes_and_include_inactive_rows() {
        let mut rule = annotation_rule(MatchReplaceScope::Response, MatchReplaceTarget::Body);
        rule.annotation_only_enabled = Some(false);
        rule.annotation_note = Some("x".repeat(MAX_RULE_ANNOTATION_NOTE_BYTES));
        assert_eq!(
            sanitize_match_replace_rules(vec![rule.clone(); 32]).len(),
            32
        );
        assert_eq!(
            sanitize_match_replace_rules(vec![rule.clone(); 33]).len(),
            32
        );
        rule.annotation_note.as_mut().unwrap().push('x');
        assert!(sanitize_match_replace_rules(vec![rule.clone()]).is_empty());
        rule.annotation_note = Some("  ".into());
        assert!(sanitize_match_replace_rules(vec![rule]).is_empty());
    }

    fn gzip(body: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(body).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn gzip_members_body_rule_matches_later_member_in_both_directions() {
        let compressed = [gzip(b"alpha=one;"), gzip(b"beta=two;")].concat();
        let rule = MatchReplaceRule {
            annotation_only_enabled: None,
            annotation_note: None,
            annotation_color: None,
            id: Uuid::new_v4(),
            enabled: true,
            description: "later gzip member".to_string(),
            scope: MatchReplaceScope::Response,
            target: MatchReplaceTarget::Body,
            search: "two".to_string(),
            replace: "changed".to_string(),
            regex: false,
            case_sensitive: true,
            host_pattern: String::new(),
            path_pattern: String::new(),
        };
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "gzip".parse().unwrap());
        headers.insert(
            "content-length",
            compressed.len().to_string().parse().unwrap(),
        );
        let request = EditableRequest {
            scheme: "http".to_string(),
            host: "example.com".to_string(),
            method: "POST".to_string(),
            path: "/fixture".to_string(),
            headers: vec![
                HeaderRecord {
                    name: "content-encoding".to_string(),
                    value: "gzip".to_string(),
                },
                HeaderRecord {
                    name: "content-length".to_string(),
                    value: compressed.len().to_string(),
                },
            ],
            body: STANDARD.encode(&compressed),
            body_encoding: BodyEncoding::Base64,
            preview_truncated: false,
        };
        let response = apply_response_rules(headers, Bytes::from(compressed), vec![rule.clone()]);
        assert_eq!(response.body.as_ref(), b"alpha=one;beta=changed;");
        assert!(!response.headers.contains_key("content-encoding"));
        assert_eq!(response.headers["content-length"], "23");
        let request = apply_request_rules(
            request,
            vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                scope: MatchReplaceScope::Request,
                ..rule
            }],
        );
        assert_eq!(request.request.body_bytes(), b"alpha=one;beta=changed;");
        assert!(!request
            .request
            .headers
            .iter()
            .any(|header| header.name.eq_ignore_ascii_case("content-encoding")));
        assert!(request
            .request
            .headers
            .iter()
            .any(
                |header| header.name.eq_ignore_ascii_case("content-length") && header.value == "23"
            ));
    }

    fn zlib_deflate(body: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(body).unwrap();
        encoder.finish().unwrap()
    }

    fn test_rule(description: String) -> MatchReplaceRule {
        MatchReplaceRule {
            annotation_only_enabled: None,
            annotation_note: None,
            annotation_color: None,
            id: Uuid::new_v4(),
            enabled: true,
            description,
            scope: MatchReplaceScope::Request,
            target: MatchReplaceTarget::Path,
            search: "/old".to_string(),
            replace: "/new".to_string(),
            regex: false,
            case_sensitive: false,
            host_pattern: String::new(),
            path_pattern: String::new(),
        }
    }

    #[tokio::test]
    async fn store_trims_restored_rules_to_rule_limit() {
        let rules = (0..=MAX_MATCH_REPLACE_RULES)
            .map(|index| test_rule(format!("restored rule {index}")))
            .collect::<Vec<_>>();

        let store = MatchReplaceStore::from_rules(rules);

        assert_eq!(store.len().await, MAX_MATCH_REPLACE_RULES);
    }

    #[tokio::test]
    async fn store_drops_restored_invalid_rules() {
        let valid = test_rule("valid".to_string());
        let mut invalid_regex = test_rule("invalid regex".to_string());
        invalid_regex.regex = true;
        invalid_regex.search = "(".to_string();
        let mut oversized = test_rule("oversized".to_string());
        oversized.description = "x".repeat(MAX_MATCH_REPLACE_FIELD_BYTES + 1);

        let store = MatchReplaceStore::from_rules(vec![invalid_regex, valid.clone(), oversized]);
        let rules = store.snapshot().await;

        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, valid.id);
    }

    #[tokio::test]
    async fn applies_request_rule_to_path_and_header_values() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "rewrite host".to_string(),
                scope: MatchReplaceScope::Request,
                target: MatchReplaceTarget::Any,
                search: "example.com".to_string(),
                replace: "internal.local".to_string(),
                regex: false,
                case_sensitive: false,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let applied = store
            .apply_request(EditableRequest {
                scheme: "https".to_string(),
                host: "example.com".to_string(),
                method: "GET".to_string(),
                path: "/api/example.com".to_string(),
                headers: vec![HeaderRecord {
                    name: "host".to_string(),
                    value: "example.com".to_string(),
                }],
                body: "hello example.com".to_string(),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            })
            .await;

        assert_eq!(applied.request.host, "example.com");
        assert_eq!(applied.request.headers[0].value, "internal.local");
        assert_eq!(applied.request.path, "/api/internal.local");
        assert!(applied.request.body.contains("internal.local"));
        assert_eq!(applied.notes.len(), 1);
    }

    #[tokio::test]
    async fn request_body_rule_refreshes_existing_content_length() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "grow body".to_string(),
                scope: MatchReplaceScope::Request,
                target: MatchReplaceTarget::Body,
                search: "tiny".to_string(),
                replace: "larger-body".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let applied = store
            .apply_request(EditableRequest {
                scheme: "https".to_string(),
                host: "example.com".to_string(),
                method: "POST".to_string(),
                path: "/".to_string(),
                headers: vec![HeaderRecord {
                    name: "Content-Length".to_string(),
                    value: "4".to_string(),
                }],
                body: "tiny".to_string(),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            })
            .await;

        assert_eq!(applied.request.body, "larger-body");
        assert_eq!(
            applied
                .request
                .headers
                .iter()
                .find(|header| header.name.eq_ignore_ascii_case("content-length"))
                .map(|header| header.value.as_str()),
            Some("11")
        );
    }

    #[tokio::test]
    async fn request_body_rule_applies_to_gzip_body_and_strips_encoding() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "rewrite compressed request".to_string(),
                scope: MatchReplaceScope::Request,
                target: MatchReplaceTarget::Body,
                search: "tiny".to_string(),
                replace: "larger-body".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let compressed = gzip(b"tiny");
        let applied = store
            .apply_request(EditableRequest {
                scheme: "https".to_string(),
                host: "example.com".to_string(),
                method: "POST".to_string(),
                path: "/".to_string(),
                headers: vec![
                    HeaderRecord {
                        name: "Content-Encoding".to_string(),
                        value: "gzip".to_string(),
                    },
                    HeaderRecord {
                        name: "Content-Length".to_string(),
                        value: compressed.len().to_string(),
                    },
                ],
                body: STANDARD.encode(&compressed),
                body_encoding: BodyEncoding::Base64,
                preview_truncated: false,
            })
            .await;

        assert_eq!(applied.request.body, "larger-body");
        assert_eq!(applied.request.body_encoding, BodyEncoding::Utf8);
        assert!(applied
            .request
            .headers
            .iter()
            .all(|header| !header.name.eq_ignore_ascii_case("content-encoding")));
        assert_eq!(
            applied
                .request
                .headers
                .iter()
                .find(|header| header.name.eq_ignore_ascii_case("content-length"))
                .map(|header| header.value.as_str()),
            Some("11")
        );
        assert_eq!(applied.notes.len(), 1);
    }

    #[tokio::test]
    async fn request_body_rule_leaves_unmatched_gzip_body_untouched() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "no match".to_string(),
                scope: MatchReplaceScope::Request,
                target: MatchReplaceTarget::Body,
                search: "absent".to_string(),
                replace: "larger-body".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let compressed = gzip(b"tiny");
        let applied = store
            .apply_request(EditableRequest {
                scheme: "https".to_string(),
                host: "example.com".to_string(),
                method: "POST".to_string(),
                path: "/".to_string(),
                headers: vec![
                    HeaderRecord {
                        name: "Content-Encoding".to_string(),
                        value: "gzip".to_string(),
                    },
                    HeaderRecord {
                        name: "Content-Length".to_string(),
                        value: compressed.len().to_string(),
                    },
                ],
                body: STANDARD.encode(&compressed),
                body_encoding: BodyEncoding::Base64,
                preview_truncated: false,
            })
            .await;

        assert_eq!(applied.request.body_encoding, BodyEncoding::Base64);
        assert_eq!(applied.request.try_body_bytes().unwrap(), compressed);
        assert_eq!(
            applied
                .request
                .headers
                .iter()
                .find(|header| header.name.eq_ignore_ascii_case("content-encoding"))
                .map(|header| header.value.as_str()),
            Some("gzip")
        );
        assert!(applied.notes.is_empty());
    }

    #[tokio::test]
    async fn request_header_value_rule_normalizes_existing_content_length() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "bad content length edit".to_string(),
                scope: MatchReplaceScope::Request,
                target: MatchReplaceTarget::HeaderValue,
                search: "4".to_string(),
                replace: "999".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let applied = store
            .apply_request(EditableRequest {
                scheme: "https".to_string(),
                host: "example.com".to_string(),
                method: "POST".to_string(),
                path: "/".to_string(),
                headers: vec![HeaderRecord {
                    name: "Content-Length".to_string(),
                    value: "4".to_string(),
                }],
                body: "body".to_string(),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            })
            .await;

        assert_eq!(
            applied
                .request
                .headers
                .iter()
                .find(|header| header.name.eq_ignore_ascii_case("content-length"))
                .map(|header| header.value.as_str()),
            Some("4")
        );
        assert_eq!(applied.notes.len(), 1);
    }

    #[tokio::test]
    async fn invalid_header_name_replacement_is_ignored() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "invalid header".to_string(),
                scope: MatchReplaceScope::Request,
                target: MatchReplaceTarget::HeaderName,
                search: "X-Test".to_string(),
                replace: "Bad Header".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let applied = store
            .apply_request(EditableRequest {
                scheme: "https".to_string(),
                host: "example.com".to_string(),
                method: "GET".to_string(),
                path: "/".to_string(),
                headers: vec![HeaderRecord {
                    name: "X-Test".to_string(),
                    value: "kept".to_string(),
                }],
                body: String::new(),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            })
            .await;

        assert_eq!(applied.request.headers[0].name, "X-Test");
        assert!(applied.notes.is_empty());
    }

    #[tokio::test]
    async fn response_body_rule_refreshes_existing_content_length() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "grow response".to_string(),
                scope: MatchReplaceScope::Response,
                target: MatchReplaceTarget::Body,
                search: "tiny".to_string(),
                replace: "larger-body".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let mut headers = HeaderMap::new();
        headers.insert("content-length", "4".parse().unwrap());
        let applied = store
            .apply_response(headers, Bytes::from_static(b"tiny"))
            .await;

        assert_eq!(applied.body.as_ref(), b"larger-body");
        assert_eq!(applied.headers.get("content-length").unwrap(), "11");
    }

    #[tokio::test]
    async fn response_header_value_rule_normalizes_existing_content_length() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "bad content length edit".to_string(),
                scope: MatchReplaceScope::Response,
                target: MatchReplaceTarget::HeaderValue,
                search: "4".to_string(),
                replace: "999".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let mut headers = HeaderMap::new();
        headers.insert("content-length", "4".parse().unwrap());
        let applied = store
            .apply_response(headers, Bytes::from_static(b"body"))
            .await;

        assert_eq!(applied.body.as_ref(), b"body");
        assert_eq!(applied.headers.get("content-length").unwrap(), "4");
        assert_eq!(applied.notes.len(), 1);
    }

    #[tokio::test]
    async fn response_body_rule_applies_to_gzip_body_and_strips_encoding() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "rewrite compressed response".to_string(),
                scope: MatchReplaceScope::Response,
                target: MatchReplaceTarget::Body,
                search: "tiny".to_string(),
                replace: "larger-body".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let compressed = gzip(b"tiny");
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "gzip".parse().unwrap());
        headers.insert(
            "content-length",
            compressed.len().to_string().parse().unwrap(),
        );
        let applied = store.apply_response(headers, Bytes::from(compressed)).await;

        assert_eq!(applied.body.as_ref(), b"larger-body");
        assert!(applied.headers.get("content-encoding").is_none());
        assert_eq!(applied.headers.get("content-length").unwrap(), "11");
        assert_eq!(applied.notes.len(), 1);
    }

    #[tokio::test]
    async fn response_body_rule_applies_to_zlib_deflate_body_and_strips_encoding() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "rewrite deflate response".to_string(),
                scope: MatchReplaceScope::Response,
                target: MatchReplaceTarget::Body,
                search: "tiny".to_string(),
                replace: "larger-body".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let compressed = zlib_deflate(b"tiny");
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "deflate".parse().unwrap());
        headers.insert(
            "content-length",
            compressed.len().to_string().parse().unwrap(),
        );
        let applied = store.apply_response(headers, Bytes::from(compressed)).await;

        assert_eq!(applied.body.as_ref(), b"larger-body");
        assert!(applied.headers.get("content-encoding").is_none());
        assert_eq!(applied.headers.get("content-length").unwrap(), "11");
        assert_eq!(applied.notes.len(), 1);
    }

    #[tokio::test]
    async fn response_body_rule_leaves_unmatched_gzip_body_untouched() {
        let store = MatchReplaceStore::new();
        store
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: "no match".to_string(),
                scope: MatchReplaceScope::Response,
                target: MatchReplaceTarget::Body,
                search: "absent".to_string(),
                replace: "larger-body".to_string(),
                regex: false,
                case_sensitive: true,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let compressed = gzip(b"tiny");
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "gzip".parse().unwrap());
        headers.insert(
            "content-length",
            compressed.len().to_string().parse().unwrap(),
        );
        let applied = store
            .apply_response(headers, Bytes::from(compressed.clone()))
            .await;

        assert_eq!(applied.body.as_ref(), compressed.as_slice());
        assert_eq!(applied.headers.get("content-encoding").unwrap(), "gzip");
        assert_eq!(
            applied.headers.get("content-length").unwrap(),
            compressed.len().to_string().as_str()
        );
        assert!(applied.notes.is_empty());
    }

    #[test]
    fn response_header_rule_preserves_representation_content_length_on_head_and_304() {
        let rules = vec![MatchReplaceRule {
            annotation_only_enabled: None,
            annotation_note: None,
            annotation_color: None,
            id: Uuid::new_v4(),
            enabled: true,
            description: "tag header".to_string(),
            scope: MatchReplaceScope::Response,
            target: MatchReplaceTarget::HeaderValue,
            search: "orig-one".to_string(),
            replace: "orig-two".to_string(),
            regex: false,
            case_sensitive: true,
            host_pattern: String::new(),
            path_pattern: String::new(),
        }];
        let mut headers = HeaderMap::new();
        headers.insert("x-orig", "orig-one".parse().unwrap());
        headers.insert("content-length", "12345".parse().unwrap());

        let applied = apply_response_rules_with_bodyless(headers, Bytes::new(), rules, true);
        assert_eq!(applied.headers.get("x-orig").unwrap(), "orig-two");
        assert_eq!(applied.headers.get("content-length").unwrap(), "12345");
    }

    #[test]
    fn no_active_response_rules_preserves_raw_non_utf8_header_bytes() {
        let mut headers = HeaderMap::new();
        let raw_latin1 =
            http::HeaderValue::from_bytes(b"attachment; filename=\"caf\xe9.txt\"").unwrap();
        headers.insert("content-disposition", raw_latin1.clone());

        let applied = apply_response_rules_with_bodyless(
            headers,
            Bytes::from_static(b"ok"),
            Vec::new(),
            false,
        );
        assert_eq!(
            applied
                .headers
                .get("content-disposition")
                .unwrap()
                .as_bytes(),
            raw_latin1.as_bytes()
        );
        assert!(!applied.traffic_changed);
    }

    #[test]
    fn annotation_only_response_rule_preserves_raw_non_utf8_header_bytes() {
        let mut headers = HeaderMap::new();
        let raw_latin1 =
            http::HeaderValue::from_bytes(b"attachment; filename=\"caf\xe9.txt\"").unwrap();
        headers.insert("content-disposition", raw_latin1.clone());

        let rules = vec![MatchReplaceRule {
            id: Uuid::new_v4(),
            enabled: true,
            description: "annotate only".to_string(),
            scope: MatchReplaceScope::Response,
            target: MatchReplaceTarget::Body,
            search: "ok".to_string(),
            replace: String::new(),
            regex: false,
            case_sensitive: false,
            host_pattern: String::new(),
            path_pattern: String::new(),
            annotation_only_enabled: Some(true),
            annotation_note: Some("matched".to_string()),
            annotation_color: Some("blue".to_string()),
        }];

        let applied =
            apply_response_rules_with_bodyless(headers, Bytes::from_static(b"ok"), rules, false);
        assert_eq!(
            applied
                .headers
                .get("content-disposition")
                .unwrap()
                .as_bytes(),
            raw_latin1.as_bytes()
        );
        assert!(!applied.traffic_changed);
        assert_eq!(applied.annotations.color.as_deref(), Some("blue"));
    }

    #[test]
    fn prop_bodyless_response_never_fabricates_body_and_preserves_representation_cl_and_obs_text() {
        for byte in 0x80u8..=0xfe {
            let raw_obs = vec![b'v', b'-', byte, b'-', b'x'];
            let mut headers = HeaderMap::new();
            headers.insert("x-obs", http::HeaderValue::from_bytes(&raw_obs).unwrap());
            headers.insert("x-edit", http::HeaderValue::from_static("before"));
            headers.insert("content-length", http::HeaderValue::from_static("999"));
            let rules = vec![
                MatchReplaceRule {
                    id: Uuid::new_v4(),
                    enabled: true,
                    description: "edit header".into(),
                    scope: MatchReplaceScope::Response,
                    target: MatchReplaceTarget::HeaderValue,
                    search: "before".into(),
                    replace: "after".into(),
                    regex: false,
                    case_sensitive: true,
                    host_pattern: String::new(),
                    path_pattern: String::new(),
                    annotation_only_enabled: None,
                    annotation_note: None,
                    annotation_color: None,
                },
                MatchReplaceRule {
                    id: Uuid::new_v4(),
                    enabled: true,
                    description: "empty regex body edit".into(),
                    scope: MatchReplaceScope::Response,
                    target: MatchReplaceTarget::Body,
                    search: "^$".into(),
                    replace: "FABRICATED".into(),
                    regex: true,
                    case_sensitive: true,
                    host_pattern: String::new(),
                    path_pattern: String::new(),
                    annotation_only_enabled: None,
                    annotation_note: None,
                    annotation_color: None,
                },
            ];
            let applied = apply_response_rules_with_bodyless(headers, Bytes::new(), rules, true);
            assert!(applied.body.is_empty());
            assert_eq!(
                applied.headers.get("x-obs").unwrap().as_bytes(),
                raw_obs.as_slice()
            );
            assert_eq!(
                applied.headers.get("content-length").unwrap().as_bytes(),
                b"999"
            );
            assert_eq!(applied.headers.get("x-edit").unwrap().as_bytes(), b"after");
        }
    }
}
