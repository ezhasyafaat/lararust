use laravel::axum::body::{Body, to_bytes};
use laravel::http::client::{self, reqwest::redirect::Policy};
use laravel::prelude::*;

const SKIPPED_HEADERS: &[&str] = &["host", "content-length", "connection", "transfer-encoding", "keep-alive"];

pub async fn forward(request: Request) -> laravel::Result<Response> {
    let origin = std::env::var("LARAVEL_PHP_URL").unwrap_or_else(|_| "http://127.0.0.1:8001".to_owned());
    let (parts, body) = request.into_http().into_parts();
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    let bytes = to_bytes(body, usize::MAX)
        .await
        .map_err(|error| laravel::Error::new(StatusCode::BAD_REQUEST, error))?;

    let headers = parts
        .headers
        .iter()
        .filter(|(name, _)| !SKIPPED_HEADERS.contains(&name.as_str()))
        .filter_map(|(name, value)| Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned())));
    let mut pending = client::request(parts.method.clone(), format!("{origin}{path}"))
        .headers(headers)
        .configure_transport(|transport| transport.redirect(Policy::none()));
    if !bytes.is_empty() {
        let content_type = parts
            .headers
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream");
        pending = pending.body(bytes, content_type);
    }
    let upstream = pending.await?;

    let mut response = laravel::axum::http::Response::builder().status(upstream.status());
    for (name, value) in upstream.headers() {
        if !SKIPPED_HEADERS.contains(&name.as_str()) {
            response = response.header(name, value);
        }
    }
    let response = response
        .body(Body::from(upstream.bytes().clone()))
        .map_err(|error| laravel::Error::new(StatusCode::BAD_GATEWAY, error))?;

    Ok(Response::new(response))
}
