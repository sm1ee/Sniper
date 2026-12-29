use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    sniper::init_tracing();
    sniper::platform::raise_open_file_limit();
    sniper::run().await
}
