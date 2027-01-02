//! Everything served over HTTP: the JSON API, the agent tools and the photos.

mod api;
mod guard;
mod limit;
mod sign_in;

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    http::{HeaderName, HeaderValue, Method, StatusCode, header},
    middleware,
    routing::get,
};
use sqlx::PgPool;
use tower::ServiceBuilder;
use tower_http::{
    cors::CorsLayer, services::ServeDir, set_header::SetResponseHeaderLayer, timeout::TimeoutLayer,
    trace::TraceLayer,
};

use crate::{config::Config, mcp, seller_mcp};

struct App {
    pool: PgPool,
    config: Config,
}

type Shared = Arc<App>;

pub fn app(pool: PgPool, config: Config) -> Router {
    let limiter = Arc::new(limit::Limiter::new(
        config.rate_limit_per_minute,
        config.trusted_proxies.clone(),
    ));
    let photos = ServiceBuilder::new()
        .layer(header(header::CACHE_CONTROL, "public, max-age=3600"))
        .service(ServeDir::new(&config.photos_dir));
    // Outside the rate limit, so a front end can also read the error when it is over the limit.
    let cors = CorsLayer::new()
        .allow_origin(config.allowed_origins.clone())
        .allow_methods([Method::GET])
        .allow_headers([header::CONTENT_TYPE])
        .expose_headers([header::RETRY_AFTER]);
    let tools = mcp::service(pool.clone(), &config);
    // Without a way to sign in, the seller tools have no address at all.
    let mut selling = Router::new();
    if config.google.is_some() || config.test_seller_token.is_some() {
        let guard = guard::Guard::new(pool.clone(), &config);
        selling = selling
            .route_service("/seller/mcp", seller_mcp::service(pool.clone(), &config))
            .layer(middleware::from_fn_with_state(guard, guard::require));
    }
    if let Some(google) = config.google.clone() {
        selling = selling.merge(sign_in::routes(pool.clone(), &config, google));
    }
    let state = Arc::new(App { pool, config });

    Router::new()
        .route("/api/items", get(api::search))
        .route("/api/items/{id}", get(api::item))
        .route_service("/mcp", tools)
        .with_state(state)
        .merge(selling)
        .method_not_allowed_fallback(api::wrong_method)
        .fallback(api::not_found)
        .layer(middleware::from_fn_with_state(limiter, limit::enforce))
        .nest_service("/photos", photos)
        .layer(
            ServiceBuilder::new()
                .layer(TraceLayer::new_for_http().make_span_with(|request: &axum::extract::Request| {
                    // The path only: what someone searched for stays out of the logs.
                    tracing::info_span!("request", method = %request.method(), path = request.uri().path())
                }))
                // Most replies are not pages, so a browser that opens one may load nothing from it.
                .layer(SetResponseHeaderLayer::if_not_present(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
                ))
                .layer(header(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
                .layer(cors)
                .layer(TimeoutLayer::with_status_code(StatusCode::SERVICE_UNAVAILABLE, Duration::from_secs(10))),
        )
}

fn header(name: HeaderName, value: &'static str) -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
}
