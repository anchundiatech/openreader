mod epub;

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use tokio::sync::Semaphore;
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};

const MAX_UPLOAD: usize = 30 * 1024 * 1024;

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

/// Recibe el EPUB, lo convierte en memoria y lo descarta. No se guarda ni se registra nada.
async fn open_book(State(slots): State<Arc<Semaphore>>, body: Bytes) -> Response {
    let Ok(_slot) = slots.try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "Servidor ocupado, intenta de nuevo");
    };
    // El permiso viaja con la tarea: se libera al terminar, aunque el cliente se desconecte.
    let task = tokio::task::spawn_blocking(move || {
        let _slot = _slot;
        epub::parse(&body)
    });
    match task.await {
        Ok(Ok(book)) => Json(book).into_response(),
        Ok(Err(message)) => error(StatusCode::UNPROCESSABLE_ENTITY, &message),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "No se pudo procesar el libro"),
    }
}

fn header_layer(name: HeaderName, value: &'static str) -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let address = std::env::var("ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());
    let dist = std::env::var("DIST_DIR").unwrap_or_else(|_| "../frontend/dist".into());

    let app = Router::new()
        .route("/api/epub", post(open_book))
        .with_state(Arc::new(Semaphore::new(4)))
        .fallback_service(ServeDir::new(dist))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
        .layer(header_layer(header::CACHE_CONTROL, "no-store"))
        .layer(header_layer(header::REFERRER_POLICY, "no-referrer"))
        .layer(header_layer(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(header_layer(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
        ));

    let listener = tokio::net::TcpListener::bind(&address).await?;
    println!("Escuchando en http://{address}");
    axum::serve(listener, app).await
}
