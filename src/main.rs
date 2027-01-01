use std::{env, error::Error, net::SocketAddr};

use good_turn::{config::Config, db, seed, web};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let url = env::var("DATABASE_URL")
        .map_err(|_| "Set DATABASE_URL, for example postgres://localhost/good_turn")?;
    let pool = db::connect(&url).await?;
    db::migrate(&pool).await?;

    match env::args().nth(1).as_deref() {
        Some("seed") => {
            let count = seed::sample_stock(&pool).await?;
            println!("Loaded {count} sample items.");
        }
        None | Some("serve") => {
            let address: SocketAddr = env::var("LISTEN")
                .unwrap_or_else(|_| "127.0.0.1:3000".into())
                .parse()
                .map_err(|_| "LISTEN must look like 127.0.0.1:3000")?;
            let app = web::app(pool, Config::from_env()?);
            let listener = tokio::net::TcpListener::bind(address).await?;
            tracing::info!("Good Turn is at http://{address}");
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await?;
        }
        Some(other) => return Err(format!("Unknown command {other}. Use serve or seed.").into()),
    }
    Ok(())
}
