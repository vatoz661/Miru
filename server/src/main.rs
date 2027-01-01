#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "izleme_server=info,tower_http=info".into()),
        )
        .init();

    izleme_server::run_standalone().await;
}
