//! API definitions that a person imported: OpenAPI, Swagger, Postman and the
//! schema of a GraphQL. Their endpoints are kept with the session, and Not called reads them there.

use std::{cell::Cell, path::Path, sync::Arc};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use uuid::Uuid;

use super::{postman, File};
use crate::{
    not_called::{described, distinct, schema, Named, MAX_ENDPOINTS},
    session::SessionContext,
};

const FILE: &str = "definitions.json";

/// Read from the disk each time: the list of them is opened now and then.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Definition {
    pub id: Uuid,
    /// Of the file.
    pub name: String,
    pub imported_at: DateTime<Utc>,
    pub endpoints: Vec<Named>,
}

/// `None` when it is no definition.
pub(super) fn read(file: &Value, base: Option<&Url>) -> Option<File> {
    // As Postman's own API gives a collection.
    let file = file
        .get("collection")
        .filter(|it| it.is_object())
        .unwrap_or(file);
    if let Some(schema) = schema::of(file) {
        let Some(base) = base else {
            return Some(File::NoHost { is_schema: true });
        };
        let (endpoints, unread) = schema::listed(schema, base, &Cell::default());
        return Some(File::Endpoints(endpoints, unread, 0));
    }
    let has_no_host = Cell::new(false);
    // The paths of an API stand below its address, and a query does not.
    let base = base.cloned().map(|mut base| {
        base.set_query(None);
        base
    });
    let place = |address: &str| {
        let whole = match address.strip_prefix("//") {
            Some(rest) => Url::parse(&format!("https://{rest}")),
            None => Url::parse(address),
        };
        if let Ok(whole) = whole {
            return matches!(whole.scheme(), "http" | "https").then_some(whole);
        }
        has_no_host.set(true);
        let base = base.clone()?;
        // `/` says nothing that the person who gave the address did not say.
        let is_more = !address.trim_matches('/').is_empty();
        Some(
            is_more
                .then(|| base.join(address).ok())
                .flatten()
                .unwrap_or(base),
        )
    };
    let (endpoints, mut unread) = if postman::is_one(file) {
        postman::read(file, place)
    } else {
        described(file, place, &Cell::default())?
    };
    if has_no_host.get() && base.is_none() {
        return Some(File::NoHost { is_schema: false });
    }
    let all = endpoints.len();
    let mut endpoints = distinct(endpoints);
    let repeated = all - endpoints.len();
    unread += endpoints.len().saturating_sub(MAX_ENDPOINTS);
    endpoints.truncate(MAX_ENDPOINTS);
    Some(File::Endpoints(endpoints, unread, repeated))
}

/// Keeps one. The same file again takes the place of the first, and so does
/// another schema of the same GraphQL.
pub(super) async fn add(session: &Arc<SessionContext>, new: Definition) -> anyhow::Result<()> {
    change(session, |all| {
        let origins = |of: &Definition| {
            let mut origins: Vec<_> = of.endpoints.iter().map(|it| it.origin.clone()).collect();
            origins.sort();
            origins.dedup();
            origins
        };
        let graphql = |of: &Definition| {
            let first = of.endpoints.first().filter(|it| it.by_field)?;
            Some((first.origin.clone(), first.path().to_string()))
        };
        all.retain(|it| match (graphql(it), graphql(&new)) {
            (None, None) => it.name != new.name || origins(it) != origins(&new),
            (at, new) => at != new,
        });
        all.push(new);
    })
    .await
}

/// Whether there was one.
pub(crate) async fn remove(session: &Arc<SessionContext>, id: Uuid) -> anyhow::Result<bool> {
    let was_there = of(session).await.iter().any(|it| it.id == id);
    if was_there {
        change(session, move |all| all.retain(|it| it.id != id)).await?;
    }
    Ok(was_there)
}

/// Those of a session, the oldest first.
pub(crate) async fn of(session: &SessionContext) -> Vec<Definition> {
    let path = session.storage_dir().join(FILE);
    let read = tokio::task::spawn_blocking(move || load(&path)).await;
    read.ok().and_then(Result::ok).unwrap_or_default()
}

async fn change(
    session: &Arc<SessionContext>,
    to: impl FnOnce(&mut Vec<Definition>) + Send + 'static,
) -> anyhow::Result<()> {
    let saving = session.owned_mutation_guard().await;
    let path = session.storage_dir().join(FILE);
    let write = move || {
        let _saving = saving;
        // The session was deleted meanwhile, and gets no folder again.
        anyhow::ensure!(
            path.parent().is_some_and(Path::is_dir),
            "the session is gone"
        );
        let mut all = load(&path)?;
        to(&mut all);
        crate::session::write_json(&path, &all)
    };
    tokio::task::spawn_blocking(write).await?
}

/// One that is no list of definitions is moved aside: the next save would write
/// over the only copy.
fn load(path: &Path) -> anyhow::Result<Vec<Definition>> {
    let bytes = match std::fs::read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        bytes => bytes?,
    };
    if let Ok(all) = serde_json::from_slice(&bytes) {
        return Ok(all);
    }
    // The error of a parser can quote the text, so it is not told.
    tracing::warn!(path = %path.display(), "ignoring imported definitions that are no list of them");
    crate::session::move_corrupt_session_file_aside(path, "definitions")?;
    Ok(Vec::new())
}
