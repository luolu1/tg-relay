use std::sync::OnceLock;

/// 运行配置：全部来自项目根目录 .env（BOT_TOKEN 等）。
#[derive(Debug, Clone)]
pub struct Config {
    pub bot_token: String,
    pub admin_ids: Vec<i64>,
    pub console_url: String,
    pub host: String,
    pub port: u16,
    pub db_path: String,
    pub session_secret: String,
    pub login_token_minutes: i64,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

impl Config {
    pub fn is_admin(&self, id: i64) -> bool {
        self.admin_ids.contains(&id)
    }

    pub fn panel_bind(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

pub fn config() -> &'static Config {
    CONFIG.get_or_init(|| load())
}

fn load() -> Config {
    let _ = dotenvy::dotenv();
    let get = |key: &str| std::env::var(key).unwrap_or_default().trim().to_string();

    let bot_token = get("BOT_TOKEN");
    if bot_token.is_empty() {
        eprintln!("缺少 BOT_TOKEN：请在 .env 中设置（参考 .env.example）");
        std::process::exit(1);
    }

    let admin_ids: Vec<i64> = get("ADMIN_IDS")
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<i64>().ok())
        .collect();
    if admin_ids.is_empty() {
        eprintln!("缺少 ADMIN_IDS：请在 .env 中设置管理员 Telegram ID（逗号分隔）");
        std::process::exit(1);
    }

    let host = {
        let raw = get("HOST");
        if raw.is_empty() { "0.0.0.0".into() } else { raw }
    };
    let port: u16 = get("PORT").parse().unwrap_or(8095);
    let db_path = {
        let raw = get("DB_PATH");
        if raw.is_empty() { "data/tgrelay.db".into() } else { raw }
    };
    let login_token_minutes: i64 = get("LOGIN_TOKEN_MINUTES").parse().unwrap_or(15);

    let base = {
        let raw = get("CONSOLE_URL");
        if raw.is_empty() { format!("http://127.0.0.1:{}/console", port) } else { raw }
    };
    let console_url = base.trim_end_matches('/').to_string();

    let session_secret = {
        let raw = get("SESSION_SECRET");
        if raw.is_empty() { bot_token.clone() } else { raw }
    };

    Config {
        bot_token,
        admin_ids,
        console_url,
        host,
        port,
        db_path,
        session_secret,
        login_token_minutes,
    }
}
