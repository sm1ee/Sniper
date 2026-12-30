//! The API of the saved sign-ins. The one answer with values is a request that
//! a sign-in was put on.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{looks_signed_out, newest, of, place, place_of, put, put_in_text, Answer};
use crate::{
    api::{resolve_read_session_for_optional_id, there_is_no},
    model::{EditableRequest, RequestTargetOverride, TransactionRecord},
    state::AppState,
};

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/sign-ins", get(list).post(save))
        .route("/api/sign-ins/update", post(update))
        .route("/api/sign-ins/rename", post(rename))
        .route("/api/sign-ins/remove", post(remove))
        .route("/api/sign-ins/for", post(for_request))
        .route("/api/sign-ins/put", post(put_on))
        .route("/api/transactions/:id/sign-in", get(of_record))
}

fn answer<T: Serialize>(answer: Answer<T>) -> Response {
    match answer {
        Ok(it) => Json(it).into_response(),
        Err(why) => (StatusCode::CONFLICT, why).into_response(),
    }
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    Json(state.sign_ins.list()).into_response()
}

#[derive(Deserialize)]
struct Save {
    #[serde(default)]
    session_id: Option<Uuid>,
    /// The id of a request of History, or its number.
    request: String,
    name: String,
}

async fn save(State(state): State<Arc<AppState>>, Json(it): Json<Save>) -> Response {
    let session = match resolve_read_session_for_optional_id(&state, it.session_id).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let number = it
        .request
        .trim()
        .trim_start_matches('#')
        .parse::<u64>()
        .ok();
    let id = Uuid::parse_str(it.request.trim()).ok();
    let is_it =
        |record: &TransactionRecord| Some(record.id) == id || Some(record.sequence) == number;
    let Some(record) = session.store.newest(is_it).await else {
        return (StatusCode::NOT_FOUND, "History does not have that request.").into_response();
    };
    answer(state.sign_ins.save(session.id(), &it.name, &record).await)
}

#[derive(Deserialize)]
struct Update {
    name: String,
    /// One place of it, or all it was saved for.
    #[serde(default)]
    host: Option<String>,
}

async fn update(State(state): State<Arc<AppState>>, Json(it): Json<Update>) -> Response {
    let session = match state.sign_ins.session_of(&it.name) {
        Ok(session) => session,
        Err(why) => return answer::<()>(Err(why)),
    };
    let session = match resolve_read_session_for_optional_id(&state, Some(session)).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let host = it.host.as_deref();
    answer(state.sign_ins.update(&it.name, host, &session.store).await)
}

#[derive(Deserialize)]
struct Rename {
    from: String,
    to: String,
}

async fn rename(State(state): State<Arc<AppState>>, Json(it): Json<Rename>) -> Response {
    answer(state.sign_ins.rename(&it.from, &it.to).await)
}

#[derive(Deserialize)]
struct Remove {
    name: String,
}

async fn remove(State(state): State<Arc<AppState>>, Json(it): Json<Remove>) -> Response {
    answer(state.sign_ins.remove(&it.name).await)
}

/// A request that is not sent yet.
#[derive(Deserialize)]
struct Draft {
    request: EditableRequest,
    #[serde(default)]
    target: Option<RequestTargetOverride>,
    /// For `put`: none signs it out.
    #[serde(default)]
    name: Option<String>,
    /// For `put`: the request as an editor has it.
    #[serde(default)]
    text: Option<String>,
}

#[derive(Serialize)]
struct Fitting {
    host: String,
    names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    carries: Option<String>,
    /// The one that it has older values of.
    #[serde(skip_serializing_if = "Option::is_none")]
    had: Option<String>,
}

/// The sign-ins that can go where a request goes, and the one it carries.
async fn for_request(State(state): State<Arc<AppState>>, Json(it): Json<Draft>) -> Response {
    let sign_ins = &state.sign_ins;
    let headers = &it.request.headers;
    answer(place(&it.request, it.target.as_ref()).map(|host| {
        let carries = sign_ins.carried(headers, &host);
        let had = sign_ins.had(headers, &host);
        Fitting {
            names: sign_ins.names_for(&host),
            had: had.filter(|_| carries.is_none()),
            carries,
            host,
        }
    }))
}

#[derive(Serialize)]
struct Changed {
    request: EditableRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

async fn put_on(State(state): State<Arc<AppState>>, Json(it): Json<Draft>) -> Response {
    let mut request = it.request;
    let headers = match (&it.name, place(&request, it.target.as_ref())) {
        (Some(name), Ok(place)) => newest(&state, name, &place).await,
        (Some(_), Err(why)) => Err(why),
        (None, _) => Ok(Vec::new()),
    };
    answer(headers.map(|headers| {
        put(&mut request.headers, &headers);
        let text = it.text.map(|text| put_in_text(&text, &headers));
        Changed { request, text }
    }))
}

#[derive(Deserialize)]
struct Session {
    #[serde(default)]
    session_id: Option<Uuid>,
}

#[derive(Serialize)]
struct Carried {
    name: Option<String>,
    /// Whose it is by what the row knows, also with values that came since.
    owner: Option<String>,
    host: Option<String>,
    signs_in: bool,
    signed_out: bool,
}

/// The saved sign-in that a request of History went out with, and whether its
/// answer looks signed out.
async fn of_record(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Query(it): Query<Session>,
) -> Response {
    let session = match resolve_read_session_for_optional_id(&state, it.session_id).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(record) = session.store.get(id).await else {
        return there_is_no("request", id);
    };
    let (host, headers) = (place_of(&record).ok(), &record.request.headers);
    let carried = |place: &String| state.sign_ins.had(headers, place);
    let owner = |place: &String| state.sign_ins.owner(headers, place);
    Json(Carried {
        name: host.as_ref().and_then(carried),
        owner: host.as_ref().and_then(owner),
        host,
        signs_in: !of(headers).is_empty(),
        signed_out: looks_signed_out(&record),
    })
    .into_response()
}
