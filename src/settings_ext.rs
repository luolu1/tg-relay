use serde_json::Value;

pub trait SettingsExt {
    fn u64(&self, key: &str, default: u64) -> u64;
    fn i64(&self, key: &str, default: i64) -> i64;
    fn flag(&self, key: &str) -> bool;
    fn str(&self, key: &str) -> String;
    fn str_list(&self, key: &str) -> Vec<String>;
}

impl SettingsExt for Value {
    fn u64(&self, key: &str, default: u64) -> u64 {
        self.get(key)
            .and_then(Value::as_u64)
            .unwrap_or(default)
    }

    fn i64(&self, key: &str, default: i64) -> i64 {
        self.get(key)
            .and_then(Value::as_i64)
            .unwrap_or(default)
    }

    fn flag(&self, key: &str) -> bool {
        self.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    fn str(&self, key: &str) -> String {
        self.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    fn str_list(&self, key: &str) -> Vec<String> {
        match self.get(key) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .filter(|s| !s.trim().is_empty())
                .collect(),
            Some(Value::String(raw)) => raw
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }
}
