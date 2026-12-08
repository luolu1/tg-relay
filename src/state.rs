use std::collections::HashMap;
use std::sync::{Arc, RwLock};

pub struct State {
    pub db: crate::db::Db,
    pub sessions: RwLock<HashMap<String, std::time::Instant>>,
    pub templates: minijinja::Environment<'static>,
}

/// 时间戳展示：截断小数秒，兼容旧 Python 数据的微秒格式。
fn dt_filter(value: minijinja::Value) -> Result<String, minijinja::Error> {
    let raw = value.to_string();
    if raw.is_empty() || raw == "None" {
        return Ok("—".into());
    }
    Ok(raw.chars().take(19).collect())
}

fn status_label_filter(value: minijinja::Value) -> Result<String, minijinja::Error> {
    Ok(match value.to_string().as_str() {
        "pending" => "待验证".into(),
        "verified" => "已验证".into(),
        "blacklisted" => "已拉黑".into(),
        other => other.to_string(),
    })
}

impl State {
    pub fn new() -> Arc<Self> {
        let mut templates = minijinja::Environment::new();
        templates.set_loader(minijinja::path_loader("templates"));
        templates.add_filter("dt", dt_filter);
        templates.add_filter("status_label", status_label_filter);
        Arc::new(Self {
            db: crate::db::db(),
            sessions: RwLock::new(HashMap::new()),
            templates,
        })
    }
}
