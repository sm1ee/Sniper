//! The same for a write: can a page of another site have the person's browser send
//! it and read what comes back? A browser asks the server by OPTIONS before most of
//! them, and that changes nothing, so each origin is asked for in this way. The write
//! itself goes out once at most, from the worst origin that was let through. Nobody
//! sends it signed out beside that, as it would change data once more.

use super::*;
use crate::access::{change, is_conditional, verdict::graphql_error};

/// What a write needs beside what each request has.
pub(crate) struct Write {
    /// What the person got for it.
    was: Row,
    /// The headers that a browser asks the server for, or None where it sends such a
    /// write without asking.
    asks_for: Option<Vec<String>>,
    /// Those of the app, which all go along: without one a write can reach more than
    /// the one thing.
    own: Vec<HeaderRecord>,
    /// The names of what such a page has to know.
    needs: Vec<String>,
    /// Whether only the server is asked, as the person said.
    ask_only: bool,
}

pub(super) fn is_write(method: &str) -> bool {
    matches!(method, "POST" | "PUT" | "PATCH" | "DELETE")
}

impl Write {
    pub(super) fn of(
        was: TransactionRecord,
        request: &mut EditableRequest,
        ask_only: bool,
    ) -> Self {
        // `If-None-Match: *` keeps a PUT from taking the place of what is there.
        let conditions = was.request.headers.iter().filter(|it| is_conditional(it));
        request.headers.extend(conditions.cloned());
        let kind = request.content_type().unwrap_or_default();
        let media = kind.split(';').next().unwrap_or_default().trim();
        // Of these a browser asks for no type, with any method.
        let is_plain = [
            "",
            "text/plain",
            "multipart/form-data",
            "application/x-www-form-urlencoded",
        ]
        .contains(&&*media.to_ascii_lowercase());
        let is_own = |it: &&HeaderRecord| {
            let name = it.name.trim().to_ascii_lowercase();
            !(OF_A_BROWSER.contains(&&*name)
                || OF_ITS_KIND.contains(&&*name)
                || name.starts_with("sec-")
                || name == "transfer-encoding")
        };
        let own: Vec<_> = request.headers.iter().filter(is_own).cloned().collect();
        // Without a header of its own a browser asks for nothing.
        let is_simple = request.method == "POST" && is_plain && own.is_empty();
        let mut needs = change::needs(request);
        let is_known =
            |it: &&HeaderRecord| !is_secret(&it.name, &it.value) && !signs_in(&it.name, &it.value);
        let secret = own.iter().filter(|it| !is_known(it));
        needs.extend(secret.map(|it| format!("the header {}", it.name.trim())));
        let names = own.iter().map(|it| it.name.trim().to_ascii_lowercase());
        let mut names: Vec<_> = names
            .chain((!is_plain).then(|| "content-type".to_string()))
            .collect();
        names.sort();
        names.dedup();
        Self {
            needs,
            was: Arc::new(was),
            asks_for: (!is_simple).then_some(names),
            own,
            ask_only,
        }
    }

    pub(super) fn sends(&self) -> usize {
        usize::from(!self.ask_only)
    }

    /// What the question and the write both have of a browser.
    fn begun(
        &self,
        write: &EditableRequest,
        origin: &Origin,
        has: impl Fn(&str) -> bool,
    ) -> EditableRequest {
        // The query goes as it is: without the note that it names, a delete can be one
        // of all.
        let mut asks = write.clone();
        asks.path
            .truncate(asks.path.find('?').unwrap_or(asks.path.len()));
        let (mut request, _) = sent_from(&asks, How::Reads, origin, has);
        request.path.clone_from(&write.path);
        request
    }

    /// How a browser asks whether it may send it.
    fn question(&self, write: &EditableRequest, origin: &Origin) -> EditableRequest {
        let mut request = self.begun(write, origin, |_| false);
        request.method = "OPTIONS".to_string();
        request.body.clear();
        request.body_encoding = BodyEncoding::Utf8;
        let names = self.asks_for.iter().filter(|it| !it.is_empty());
        let names = names.map(|it| ("Access-Control-Request-Headers", it.join(",")));
        let method = [("Access-Control-Request-Method", write.method.clone())];
        for (name, value) in method.into_iter().chain(names) {
            let name = name.to_string();
            request.headers.push(HeaderRecord { name, value });
        }
        request
    }

    /// The write itself.
    fn from(
        &self,
        write: &EditableRequest,
        origin: &Origin,
        has: impl Fn(&str) -> bool,
    ) -> EditableRequest {
        let mut request = self.begun(write, origin, has);
        request.headers.extend(self.own.iter().cloned());
        let is_kept = |it: &&HeaderRecord| {
            ["content-type", "content-length"].contains(&&*it.name.trim().to_ascii_lowercase())
        };
        let kept = write.headers.iter().filter(is_kept);
        request.headers.extend(kept.cloned());
        request.normalize_content_length();
        request
    }

    /// The headers without which a browser sends it unasked: of a POST all, and none
    /// help another method.
    fn unasked(&self, method: &str) -> Vec<String> {
        let names = self.asks_for.iter().filter(|_| method == "POST");
        names.flatten().cloned().collect()
    }

    /// What of the write a server does not let through that allows the origin, and
    /// the headers without which such a page can still send it.
    fn lacks(&self, answer: &TransactionRecord, method: &str) -> Option<(String, Vec<String>)> {
        let names = self.asks_for.as_ref()?;
        if !matches!(answer.status, Some(200..=299)) {
            let says = format!("answers {}", status(answer));
            return Some((says, self.unasked(method)));
        }
        // With credentials `*` is a name as any other.
        let has = |header: &str, value: &str| {
            let headers = answer.response.iter().flat_map(|it| &it.headers);
            let mut its = headers.filter(|it| it.name.eq_ignore_ascii_case(header));
            its.any(|it| it.value.split(',').any(|it| it.trim() == value))
        };
        if method != "POST" && !has("access-control-allow-methods", method) {
            return Some((format!("does not allow {method}"), Vec::new()));
        }
        let allowed = |name: &&String| {
            let headers = answer.response.iter().flat_map(|it| &it.headers);
            let mut its =
                headers.filter(|it| it.name.eq_ignore_ascii_case("access-control-allow-headers"));
            its.any(|it| {
                let mut all = it.value.split(',');
                all.any(|it| it.trim().eq_ignore_ascii_case(name))
            })
        };
        let missing: Vec<_> = names.iter().filter(|it| !allowed(it)).cloned().collect();
        let first = missing.first()?;
        Some((format!("does not allow the header {first}"), missing))
    }
}

/// What is left to say of a write that such a page can send without these headers: as
/// plain text a body needs no question.
fn not_tried(without: &[String]) -> String {
    let (kind, own): (Vec<_>, Vec<_>) = without.iter().partition(|it| *it == "content-type");
    let own = own.into_iter().map(String::as_str).collect::<Vec<_>>();
    let how = match (kind.is_empty(), own.is_empty()) {
        (true, _) => format!("without {}", own.join(", ")),
        (false, true) => "as text/plain".to_string(),
        (false, false) => format!("as text/plain and without {}", own.join(", ")),
    };
    format!(" Whether it does the same {how} was not tried.")
}

/// Whether an answer is the one that the person got, but for a time or a random value.
/// Another number can be the code of a refusal as well as a new ID.
async fn is_like(was: &Row, now: &Row) -> bool {
    let (was, now) = (Arc::clone(was), Arc::clone(now));
    let look = move || {
        let found = compare((&*was).into(), (&*now).into());
        let mut changes = in_body(&found);
        found.stopped.is_none() && changes.all(|it| it.noise)
    };
    // A long body takes a while to compare.
    tokio::task::spawn_blocking(look).await.unwrap_or(false)
}

/// Whether there is no more in it than that it was done.
fn says_little(answer: &Value) -> bool {
    match answer {
        Value::Object(fields) => fields.values().all(says_little),
        Value::Array(items) => items.iter().all(says_little),
        Value::Bool(_) | Value::Null => true,
        _ => false,
    }
}

impl Run {
    /// What HTTP has of the same write signed out, as nobody sends it for that: a row
    /// with the answer that the person got, or else one with a refusal. Another answer
    /// says nothing, as a search can have other hits the next day.
    async fn signed_out(&self, write: &Write) -> Option<(Row, bool)> {
        /// Of a write that a page sends all day.
        const MOST_READ: usize = 20;
        let (was, store) = (&write.was, &self.sender.session.store);
        let is_again = |it: &TransactionRecord| {
            let is_one = (&it.method, &it.scheme, &it.host, &it.path)
                == (&was.method, &was.scheme, &was.host, &was.path)
                && it.request.body_size == was.request.body_size
                && !may_sign_in(&it.request.headers);
            is_one.then_some(it.id)
        };
        let ids: Vec<_> = store.ids().await.into_iter().rev().map(Some).collect();
        let ids = store.read_without_bodies(&ids, is_again).await;
        let mut kept = None;
        for id in ids.into_iter().flatten().take(MOST_READ) {
            let row = store.get(id).await.map(Arc::new);
            let body = was.request.body_bytes();
            let Some(row) = row.filter(|it| it.request.body_bytes() == body) else {
                continue;
            };
            let (is_kept, verdict, _) = is_kept_from(&row, [was, was]).await;
            let is_same = row.status == was.status && is_like(was, &row).await;
            if is_same || verdict == Verdict::Same {
                return Some((row, true));
            }
            let is_refused = is_kept && verdict != Verdict::Different;
            // It can be refused for a header that it lacks.
            let has = |own: &HeaderRecord| row.request.header_value(&own.name) == Some(&own.value);
            if is_refused && write.own.iter().all(has) {
                kept.get_or_insert((row, false));
            }
        }
        kept
    }

    pub(super) async fn look_at_write(&mut self, write: &Write) -> Result<Said, Ended> {
        let nobody = self.signed_out(write).await;
        if let Some((row, true)) = &nobody {
            let says = format!("The answer is the same signed out (#{}).", row.sequence);
            return Ok(Said::new(Came::NotFound, says).by(row));
        }
        let asks = self.plan.request.request.clone();
        let (method, count) = (&asks.method, self.plan.origins.len());
        let origins = self.plan.origins.clone();
        let (mut best, mut near) = (None, None);
        for origin in &origins {
            let row = self.send(write.question(&asks, origin)).await?;
            if !allows(&row, &origin.value) {
                continue;
            }
            match write.lacks(&row, method) {
                None => {
                    best = Some((origin, row));
                    break;
                }
                Some(lacks) => _ = near.get_or_insert((origin, row, lacks)),
            }
        }
        let none = format!("OPTIONS allows none of {count} origins of another site");
        let is_asked = write.asks_for.is_some();
        if let (None, true) = (&best, is_asked) {
            let (says, without) = match &near {
                Some((origin, _, (lacks, without))) => (
                    format!("OPTIONS allows {} with credentials, but it {lacks}. The {method} did not go out.", origin.value),
                    without.clone(),
                ),
                None if method == "POST" => {
                    (format!("{none}. The POST did not go out."), write.unasked(method))
                }
                None => (
                    format!("{none}, so a browser does not send the {method} from there. It did not go out."),
                    Vec::new(),
                ),
            };
            let mut said = match without.is_empty() {
                true => Said::new(Came::NotFound, says),
                false => Said::new(Came::Unclear, says + &not_tried(&without)),
            };
            said.shown_by = near.map(|(_, row, _)| row.id);
            return Ok(said);
        }
        // From where they all go along, or as HTTP says that a browser does it.
        let from = best.as_ref().map_or(&origins[0], |it| it.0);
        let cookies = self.plan.cookies.clone();
        let [held, unsure] = may_stay(&cookies);
        let is_held = |name: &str| !from.is_same_site && held.iter().any(|it| it.name == name);
        let open = match from.is_same_site {
            true => held.iter().find(|it| it.signs_in),
            false => cookies
                .iter()
                .find(|it| it.signs_in && it.goes == Goes::Unknown)
                .or(unsure.first()),
        };
        let open = open.and_then(Cookie::says).unwrap_or_default();
        let page = from.whose.page();
        if write.ask_only {
            let says = match &best {
                Some(_) => format!("OPTIONS allows {} with credentials. The {method} did not go out, so whether such a page can read its answer is not known.{open}", from.value),
                None => format!("{none}, but a browser sends this {method} without asking. It did not go out."),
            };
            let said = Said::new(Came::Unclear, says);
            return Ok(match best {
                Some((_, row)) => said.by(&row),
                None => said,
            });
        }

        let before = self.sent;
        let its = write.from(&asks, from, |name| !is_held(name));
        let row = match self.send(its).await {
            Ok(row) => row,
            // It went, and may have changed something.
            Err(why) if self.sent > before => {
                let says = with_why(&format!("The {method} went out once"), &why);
                return Ok(Said::new(Came::Unclear, says));
            }
            Err(why) => return Err(why),
        };
        if !allows(&row, &from.value) {
            let says = match &best {
                Some(_) => format!("OPTIONS allows {0} with credentials, but the answer to the {method} does not, so such a page cannot read it.", from.value),
                None => format!("{none}, and the answer to the {method} does not allow {}.", from.value),
            };
            return Ok(Said::new(Came::NotFound, says).by(&row));
        }
        let got = format!("it allows {} with credentials", from.value);
        let gets = capital(&got);
        let stayed = held.iter().filter(|it| is_held(&it.name));
        let without = named(stayed);
        let without = match without.is_empty() {
            true => String::new(),
            false => format!(" It went without {without}."),
        };
        let unclear = |says: String| Ok(Said::new(Came::Unclear, says + &without).by(&row));
        let now = text(row.response.as_ref()).unwrap_or_default();
        let is_error = graphql_error(&row).is_some() || looks_signed_out(&row) || denies(&now);
        if is_error || !matches!(row.status, Some(200..=299)) {
            let status = status(&row);
            return match is_error && status.starts_with('2') {
                true => unclear(format!("{gets}, and the {method} gets a refusal there.")),
                false => unclear(format!("{gets}, and the {method} answers {status} there.")),
            };
        }
        if now.trim().is_empty() {
            let says = format!("{gets}, but the answer to the {method} is empty.");
            return Ok(Said::new(Came::NotFound, says).by(&row));
        }
        if !is_like(&write.was, &row).await {
            let number = self.plan.number;
            return unclear(format!(
                "{gets}, but its answer is not like that of #{number}."
            ));
        }
        if !write.needs.is_empty() {
            let needs = write.needs.join(", ");
            return unclear(format!("{gets}. Such a page has to know {needs}."));
        }

        let Some((nobody, _)) = nobody else {
            return unclear(format!("{gets}. HTTP does not show this {method} refused signed out, so whether the answer is the person's own is not known."));
        };

        let is_little = serde_json::from_str(&now).is_ok_and(|it| says_little(&it));
        let severity = match from.whose {
            Whose::Subdomain | Whose::Http => Severity::Low,
            _ if is_little => Severity::Low,
            _ => Severity::Medium,
        };
        let little = if is_little {
            " It has only a true or false in it."
        } else {
            ""
        };
        let says = format!(
            "{page} can read the answer to this {method} with the person's cookies: {got}.{open}{little}{without} Signed out it is refused (#{}).",
            nobody.sequence
        );
        let title = format!("{page} can read the answer to this {method}");
        let mut said = Said::new(Came::Found, says.clone()).by(&row);
        said.found = Some(Found {
            finding: ScannerFinding {
                path: asks.path.clone(),
                ..finding(
                    OTHER_SITE,
                    title,
                    severity,
                    says,
                    format!("{ALLOWS}{}", from.value),
                    &row,
                )
            },
            control: None,
            shows: Vec::new(),
            row,
        });
        Ok(said)
    }
}

#[cfg(test)]
#[path = "writes_tests.rs"]
mod tests;
