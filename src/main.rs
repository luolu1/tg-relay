use tg_relay::{db, state::State, web};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    db::init_schema();

    let state = State::new();
    let bot_state = state.clone();
    let web_state = state;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("构建 tokio 运行时失败");

    runtime.block_on(async move {
        // 面板与 bot 独立运行：Telegram 不可达时面板保持在线
        let web_task = tokio::spawn(async move {
            web::run_web(web_state).await;
        });
        let bot_task = tokio::spawn(async move {
            tg_relay::bot::run_bot(bot_state).await;
        });
        let _ = tokio::join!(web_task, bot_task);
    });
}
