use super::{
    http::{error, reply},
    network_change::{self, Change},
};
use crate::{
    http::{Application, Body, RequestBody},
    http_request::read_json,
    Error, Value,
};
use hyper::{Request, Response, StatusCode};
use std::sync::Arc;

pub async fn handle(request: Request<RequestBody>, app: Arc<Application>) -> Response<Body> {
    let change = match read_json(request).await {
        Ok(body) => Change::parse(&body),
        Err(_) => Err("bad_request"),
    };
    let change = match change {
        Ok(change) => change,
        Err(code) => return error(StatusCode::BAD_REQUEST, code, false),
    };
    let result = tokio::task::spawn_blocking(move || -> Result<Option<Value>, Error> {
        if !network_change::start(&app, change)? {
            return Ok(None);
        }
        let params = app
            .params
            .lock()
            .map_err(|_| Error::Source("Params lock poisoned".into()))?;
        app.system.network.snapshot(&params).map(Some)
    })
    .await;
    match result {
        Ok(Ok(Some(network))) => reply(
            StatusCode::OK,
            Value::object([("ok", Value::Bool(true)), ("network", network)]),
            false,
        ),
        Ok(Ok(None)) => error(StatusCode::CONFLICT, "busy", false),
        Ok(Err(failure)) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &failure.to_string(),
            false,
        ),
        Err(failure) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &failure.to_string(),
            false,
        ),
    }
}
