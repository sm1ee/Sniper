//! The request of a Replay tab as a card showed it to the person, and whether
//! the one that is about to go out is that one.
//!
//! The call that sends comes from the agent's run and brings a request of its
//! own, so the text that the person read is read here once more, in the way
//! `sniper-cli` reads it.

use crate::{
    api::{authorities_equivalent_for_origin, names_a_server, normalize_replay_http_version},
    model::{BodyEncoding, EditableRequest, HeaderRecord, RequestTargetOverride},
    proxy::{goes_to, server_authority},
    workspace::ReplayTabState,
};

#[derive(Debug)]
pub struct Written {
    text: String,
    /// What the text leaves out, without its body.
    base: Option<EditableRequest>,
    http_version_mode: String,
    target: RequestTargetOverride,
}

impl Written {
    pub fn of(tab: &ReplayTabState) -> Self {
        // The port of its `Host` is none of the target's.
        let port = match (&*tab.target_scheme, &*tab.target_port) {
            (scheme, "") if !tab.target_host.is_empty() => match scheme {
                "http" => "80",
                _ => "443",
            },
            (_, port) => port,
        };
        let mut base = tab.base_request.clone();
        if let Some(base) = &mut base {
            base.body.clear();
            let (scheme, host) = (tab.target_scheme.trim(), tab.target_host.trim());
            let is_given = !scheme.is_empty() && !host.is_empty();
            // `read_replay_tab` of `sniper-cli`: a text without a server goes to
            // the one beside it.
            if let (true, Ok(port)) = (is_given && !names_a_server(&base.host), port.parse()) {
                base.host = server_authority(scheme, host, port);
            }
        }
        Self {
            text: tab.request_text.clone(),
            base,
            http_version_mode: tab.http_version_mode.clone(),
            target: RequestTargetOverride {
                scheme: tab.target_scheme.clone(),
                host: tab.target_host.clone(),
                port: port.to_string(),
            },
        }
    }

    /// Whether a send is of this request, to this place and in this version.
    pub fn is(
        &self,
        request: &EditableRequest,
        target: Option<&RequestTargetOverride>,
        http_version: Option<&str>,
        unspaced: &[usize],
    ) -> bool {
        let Some((mut its, its_version)) = self.read() else {
            return false;
        };
        // Says of a captured body that it is not whole, and is not sent.
        its.preview_truncated = request.preview_truncated;
        let place = |target| goes_to(request, target).map(|place| place.to_ascii_lowercase());
        *request == its
            && http_version == its_version.as_deref()
            && unspaced == its.unspaced_in(&self.text)
            && matches!((place(target), place(Some(&self.target))), (Ok(to), Ok(its)) if to == its)
    }

    fn read(&self) -> Option<(EditableRequest, Option<String>)> {
        let text = self.text.trim_start_matches(['\r', '\n']);
        let blanks = ["\r\n\r\n", "\r\n\n", "\n\r\n", "\n\n"].into_iter();
        let blank = blanks.filter_map(|blank| Some((text.find(blank)?, blank.len())));
        let (head, body) = blank.min().map_or((text, ""), |(at, length)| {
            (&text[..at], &text[at + length..])
        });
        let head = head.replace("\r\n", "\n");
        let mut lines = head.lines();

        let line = lines.next().filter(|line| !line.is_empty())?;
        let (method, rest) = line.split_once(' ').unwrap_or((line, "/"));
        let is_version = |word: &str| {
            let start = word.get(..5);
            start.is_some_and(|start| start.eq_ignore_ascii_case("HTTP/"))
        };
        let versioned = rest.rsplit_once(' ').filter(|(_, last)| is_version(last));
        let (path, version) = match versioned {
            Some((path, version)) => (path, Some(version)),
            None => (rest, None),
        };
        let known = |version: &str| {
            normalize_replay_http_version(Some(&version.to_ascii_uppercase())).unwrap_or(None)
        };
        let version = match version {
            Some(version) => Some(known(version)?),
            None => known(&self.http_version_mode),
        };

        let headers = lines.filter(|line| !line.is_empty()).map(|line| {
            let (name, value) = line.split_once(':').filter(|(name, _)| !name.is_empty())?;
            Some(HeaderRecord {
                name: name.to_string(),
                value: value.strip_prefix(' ').unwrap_or(value).to_string(),
            })
        });
        let headers = headers.collect::<Option<Vec<_>>>()?;

        let base = self.base.as_ref();
        let (scheme, host) = base.map_or(("https", ""), |base| (&*base.scheme, &*base.host));
        let mut named = headers.iter();
        let named = named.find(|header| header.name.eq_ignore_ascii_case("host"));
        let named = named.map(|header| header.value.trim());
        // A target that is a whole URL says where it goes, unless `Host` names
        // another server. One that names none is a test of the Host.
        let whole = server_of(path).filter(|(scheme, host)| {
            named.is_none_or(|named| authorities_equivalent_for_origin(host, named, scheme))
        });
        let is_filled_in = |host: &str| ["§", "$payload$", "{{"].iter().any(|it| host.contains(it));
        let moves =
            named.filter(|named| host.is_empty() || is_filled_in(named) || names_a_server(named));
        let (scheme, host) = match (whole, moves) {
            (Some(whole), _) => whole,
            (None, named) => (scheme.to_string(), named.unwrap_or(host).to_string()),
        };
        let request = EditableRequest {
            scheme,
            host,
            method: method.to_string(),
            path: path.to_string(),
            body: body.to_string(),
            body_encoding: base.map_or(BodyEncoding::Utf8, |base| base.body_encoding.clone()),
            preview_truncated: false,
            headers,
        };
        Some((request, version))
    }
}

/// The scheme and the authority of a target that is a whole URL.
fn server_of(target: &str) -> Option<(String, String)> {
    let start = target.trim_start().to_ascii_lowercase();
    if !start.starts_with("http://") && !start.starts_with("https://") {
        return None;
    }
    let url = url::Url::parse(target).ok()?;
    let host = url.host_str()?;
    let host = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    Some((url.scheme().to_string(), host))
}
