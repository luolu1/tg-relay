use std::sync::{Mutex, MutexGuard, OnceLock};

use rusqlite::Connection;

use crate::config::config;

/// 数据库句柄（单连接 + 互斥锁，面板与机器人共用）。
#[derive(Clone)]
pub struct Db(pub &'static Mutex<Connection>);

static DB: OnceLock<Mutex<Connection>> = OnceLock::new();

fn open() -> Mutex<Connection> {
    let path = &config().db_path;
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = Connection::open(path).expect("打开 SQLite 失败");
    conn.pragma_update(None, "journal_mode", "WAL").ok();
    conn.pragma_update(None, "synchronous", "NORMAL").ok();
    conn.pragma_update(None, "busy_timeout", 5000).ok();
    conn.pragma_update(None, "foreign_keys", "ON").ok();
    Mutex::new(conn)
}

pub fn db() -> Db {
    Db(DB.get_or_init(open))
}

impl Db {
    pub fn lock(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub fn init_schema() {
    let db = db();
    let conn = db.lock();
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS users (
            id INTEGER PRIMARY KEY,
            first_name TEXT DEFAULT '',
            username TEXT DEFAULT '',
            status TEXT DEFAULT 'pending',
            created_at TEXT,
            last_seen_at TEXT,
            verified_at TEXT,
            verify_token TEXT DEFAULT '',
            captcha_attempts INTEGER DEFAULT 0,
            captcha_expires_at TEXT,
            pending_messages INTEGER DEFAULT 0,
            message_count INTEGER DEFAULT 0,
            note TEXT DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS blacklist (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL,
            reason TEXT DEFAULT '',
            added_by INTEGER,
            created_at TEXT
        );
        CREATE UNIQUE INDEX IF NOT EXISTS uq_blacklist_user ON blacklist (user_id);
        CREATE TABLE IF NOT EXISTS relay_mappings (
            id INTEGER PRIMARY KEY,
            admin_id INTEGER NOT NULL,
            admin_message_id INTEGER NOT NULL,
            user_id INTEGER NOT NULL,
            user_message_id INTEGER,
            created_at TEXT
        );
        CREATE TABLE IF NOT EXISTS relay_logs (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL,
            direction TEXT DEFAULT 'in',
            msg_type TEXT DEFAULT 'text',
            preview TEXT DEFAULT '',
            admin_id INTEGER,
            created_at TEXT
        );
        CREATE TABLE IF NOT EXISTS audit_logs (
            id INTEGER PRIMARY KEY,
            event TEXT DEFAULT '',
            user_id INTEGER,
            detail TEXT DEFAULT '',
            created_at TEXT
        );
        CREATE TABLE IF NOT EXISTS panel_logins (
            id INTEGER PRIMARY KEY,
            token_hash TEXT NOT NULL,
            expires_at TEXT NOT NULL,
            used_at TEXT,
            telegram_id INTEGER,
            created_at TEXT
        );
        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS blocked_messages (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL,
            msg_type TEXT DEFAULT 'text',
            content TEXT DEFAULT '',
            source TEXT DEFAULT '',
            created_at TEXT
        );
        CREATE INDEX IF NOT EXISTS ix_blocked_messages_user ON blocked_messages (user_id, id);
        "#,
    )
    .expect("初始化数据库表失败");

    // 旧版本数据库补列（幂等：已存在则跳过）
    let _ = conn.execute(
        "ALTER TABLE users ADD COLUMN captcha_message_id INTEGER",
        [],
    );
}

pub fn now() -> String {
    chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S").to_string()
}



// ---------------------------------------------------------------------------
// 数据记录
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
pub struct UserRow {
    pub id: i64,
    pub first_name: String,
    pub username: String,
    pub status: String,
    pub verify_token: String,
    pub captcha_attempts: i64,
    pub captcha_expires_at: Option<String>,
    pub pending_messages: i64,
    pub message_count: i64,
    pub last_seen_at: Option<String>,
    pub captcha_message_id: Option<i64>,
}

const USER_COLS: &str = "id, first_name, username, status, verify_token, captcha_attempts, \
     captcha_expires_at, pending_messages, message_count, last_seen_at, captcha_message_id";

impl UserRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(UserRow {
            id: row.get(0)?,
            first_name: row.get::<_, String>(1).unwrap_or_default(),
            username: row.get::<_, String>(2).unwrap_or_default(),
            status: row.get::<_, String>(3).unwrap_or_else(|_| "pending".into()),
            verify_token: row.get::<_, String>(4).unwrap_or_default(),
            captcha_attempts: row.get::<_, i64>(5).unwrap_or(0),
            captcha_expires_at: row.get(6)?,
            pending_messages: row.get::<_, i64>(7).unwrap_or(0),
            message_count: row.get::<_, i64>(8).unwrap_or(0),
            last_seen_at: row.get(9)?,
            captcha_message_id: row.get::<_, Option<i64>>(10).ok().flatten(),
        })
    }
}

pub fn get_user(db: &Db, user_id: i64) -> Option<UserRow> {
    let conn = db.lock();
    conn.query_row(
        &format!("SELECT {USER_COLS} FROM users WHERE id = ?1"),
        [user_id],
        UserRow::from_row,
    )
    .ok()
}

/// 取用户行；不存在则建档（status=pending）。
pub fn get_or_create_user(db: &Db, user_id: i64, first_name: &str, username: &str) -> UserRow {
    if let Some(user) = get_user(db, user_id) {
        return user;
    }
    let now = now();
    {
        let conn = db.lock();
        let _ = conn.execute(
            "INSERT OR IGNORE INTO users (id, first_name, username, status, created_at, last_seen_at)
             VALUES (?1, ?2, ?3, 'pending', ?4, ?4)",
            rusqlite::params![user_id, first_name, username, now],
        );
    }
    get_user(db, user_id).expect("建档后必须能读取")
}

pub fn touch_user(db: &Db, user_id: i64, first_name: &str, username: &str) {
    let now = now();
    let conn = db.lock();
    let _ = conn.execute(
        "UPDATE users SET first_name = ?2, username = ?3, last_seen_at = ?4 WHERE id = ?1",
        rusqlite::params![user_id, first_name, username, now],
    );
}

pub fn upsert_user(
    db: &Db,
    user_id: i64,
    first_name: &str,
    username: &str,
) -> UserRow {
    let user = get_or_create_user(db, user_id, first_name, username);
    touch_user(db, user_id, first_name, username);
    user
}

pub fn set_user_status(db: &Db, user_id: i64, status: &str) {
    let verified_at = if status == "verified" { Some(now()) } else { None };
    let conn = db.lock();
    let _ = conn.execute(
        "UPDATE users SET status = ?2, verified_at = COALESCE(?3, verified_at) WHERE id = ?1",
        rusqlite::params![user_id, status, verified_at],
    );
}

pub fn start_captcha_session(
    db: &Db,
    user_id: i64,
    token: &str,
    expires_at: &str,
    reset_attempts: bool,
    captcha_message_id: Option<i64>,
) {
    let conn = db.lock();
    let _ = conn.execute(
        "UPDATE users SET verify_token = ?2, captcha_expires_at = ?3,
                captcha_attempts = CASE WHEN ?4 = 1 THEN 0 ELSE captcha_attempts END,
                pending_messages = 0, captcha_message_id = ?5
         WHERE id = ?1",
        rusqlite::params![user_id, token, expires_at, reset_attempts as i64, captcha_message_id],
    );
}

pub fn increment_captcha_attempts(db: &Db, user_id: i64) -> i64 {
    let conn = db.lock();
    conn.query_row(
        "UPDATE users SET captcha_attempts = captcha_attempts + 1
         WHERE id = ?1 RETURNING captcha_attempts",
        [user_id],
        |row| row.get(0),
    )
    .unwrap_or(0)
}

pub fn clear_captcha_session(db: &Db, user_id: i64) {
    let conn = db.lock();
    let _ = conn.execute(
        "UPDATE users SET verify_token = '', captcha_expires_at = NULL,
                captcha_attempts = 0, pending_messages = 0
         WHERE id = ?1",
        [user_id],
    );
}

pub fn increment_pending_messages(db: &Db, user_id: i64) -> i64 {
    let conn = db.lock();
    conn.query_row(
        "UPDATE users SET pending_messages = pending_messages + 1
         WHERE id = ?1 RETURNING pending_messages",
        [user_id],
        |row| row.get(0),
    )
    .unwrap_or(0)
}

pub fn increment_message_count(db: &Db, user_id: i64) {
    let conn = db.lock();
    let _ = conn.execute(
        "UPDATE users SET message_count = message_count + 1 WHERE id = ?1",
        [user_id],
    );
}

pub fn sweep_expired_captchas(db: &Db) -> usize {
    let now = now();
    let conn = db.lock();
    conn.execute(
        "UPDATE users SET verify_token = '', captcha_expires_at = NULL,
                captcha_attempts = 0, pending_messages = 0
         WHERE verify_token != '' AND captcha_expires_at IS NOT NULL
           AND captcha_expires_at < ?1",
        [now],
    )
    .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// 黑名单
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
pub struct BlacklistEntry {
    pub id: i64,
    pub user_id: i64,
    pub reason: String,
    pub created_at: Option<String>,
}

pub fn blacklist_user(db: &Db, user_id: i64, reason: &str, added_by: Option<i64>) {
    let now = now();
    let conn = db.lock();
    let _ = conn.execute(
        "INSERT INTO users (id, status, created_at, last_seen_at) VALUES (?1, 'blacklisted', ?2, ?2)
         ON CONFLICT(id) DO UPDATE SET status = 'blacklisted',
             verify_token = '', captcha_expires_at = NULL",
        rusqlite::params![user_id, now],
    );
    let _ = conn.execute(
        "INSERT INTO blacklist (user_id, reason, added_by, created_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(user_id) DO UPDATE SET reason = excluded.reason",
        rusqlite::params![user_id, reason, added_by, now],
    );
}

pub fn unblacklist_user(db: &Db, user_id: i64) {
    let now = now();
    let conn = db.lock();
    let _ = conn.execute(
        "UPDATE users SET status = 'pending', verify_token = '', captcha_expires_at = NULL,
                captcha_attempts = 0, pending_messages = 0, last_seen_at = ?2
         WHERE id = ?1",
        rusqlite::params![user_id, now],
    );
    let _ = conn.execute("DELETE FROM blacklist WHERE user_id = ?1", [user_id]);
}

pub fn list_blacklist(db: &Db, q: &str) -> Vec<BlacklistEntry> {
    let conn = db.lock();
    let mut out = Vec::new();
    if q.trim().trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) && !q.trim().is_empty() {
        let uid: i64 = q.trim().trim_start_matches('-').parse().unwrap_or(-1);
        let mut stmt = conn
            .prepare("SELECT id, user_id, reason, created_at FROM blacklist WHERE user_id = ?1 ORDER BY id DESC LIMIT 300")
            .unwrap();
        let rows = stmt
            .query_map([uid], |row| {
                Ok(BlacklistEntry {
                    id: row.get(0)?,
                    user_id: row.get(1)?,
                    reason: row.get::<_, String>(2).unwrap_or_default(),
                    created_at: row.get(3)?,
                })
            })
            .unwrap();
        for entry in rows.flatten() {
            out.push(entry);
        }
        return out;
    }
    let like = format!("%{}%", q.trim());
    let mut stmt = conn
        .prepare("SELECT id, user_id, reason, created_at FROM blacklist WHERE reason LIKE ?1 ORDER BY id DESC LIMIT 300")
        .unwrap();
    let rows = stmt
        .query_map([&like], |row| {
            Ok(BlacklistEntry {
                id: row.get(0)?,
                user_id: row.get(1)?,
                reason: row.get::<_, String>(2).unwrap_or_default(),
                created_at: row.get(3)?,
            })
        })
        .unwrap();
    for entry in rows.flatten() {
        out.push(entry);
    }
    out
}

// ---------------------------------------------------------------------------
// 拦截消息（封禁触发内容 + 拉黑后消息，供面板复核误封）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
pub struct BlockedMessage {
    pub id: i64,
    pub user_id: i64,
    pub msg_type: String,
    pub content: String,
    pub source: String,
    pub created_at: Option<String>,
}

const BLOCKED_KEEP_PER_USER: i64 = 20;

pub fn add_blocked_message(db: &Db, user_id: i64, msg_type: &str, content: &str, source: &str) {
    let now = now();
    let content: String = content.chars().take(500).collect();
    let conn = db.lock();
    let _ = conn.execute(
        "INSERT INTO blocked_messages (user_id, msg_type, content, source, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![user_id, msg_type, content, source, now],
    );
    // 每用户只保留最近 N 条，防止被拉黑机器人无限刷库
    let _ = conn.execute(
        "DELETE FROM blocked_messages WHERE user_id = ?1 AND id NOT IN (
             SELECT id FROM blocked_messages WHERE user_id = ?1
             ORDER BY id DESC LIMIT ?2)",
        rusqlite::params![user_id, BLOCKED_KEEP_PER_USER],
    );
}

pub fn list_blocked_messages(db: &Db, q: &str) -> Vec<BlockedMessage> {
    let conn = db.lock();
    let mut out = Vec::new();
    let q = q.trim();
    let sql = if !q.is_empty() && q.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) {
        "SELECT id, user_id, msg_type, content, source, created_at FROM blocked_messages
         WHERE user_id = ?1 ORDER BY id DESC LIMIT 300"
    } else if !q.is_empty() {
        "SELECT id, user_id, msg_type, content, source, created_at FROM blocked_messages
         WHERE content LIKE ?1 ORDER BY id DESC LIMIT 300"
    } else {
        "SELECT id, user_id, msg_type, content, source, created_at FROM blocked_messages
         ORDER BY id DESC LIMIT 300"
    };
    if let Ok(mut stmt) = conn.prepare(sql) {
        let rows = if q.is_empty() {
            stmt.query_map([], map_blocked).unwrap()
        } else if q.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) && !q.is_empty() {
            stmt.query_map(
                rusqlite::params![q.trim_start_matches('-').parse::<i64>().unwrap_or(-1)],
                map_blocked,
            )
            .unwrap()
        } else {
            stmt.query_map(rusqlite::params![format!("%{q}%")], map_blocked)
            .unwrap()
        };
        for entry in rows.flatten() {
            out.push(entry);
        }
    }
    out
}

fn map_blocked(row: &rusqlite::Row<'_>) -> rusqlite::Result<BlockedMessage> {
    Ok(BlockedMessage {
        id: row.get(0)?,
        user_id: row.get(1)?,
        msg_type: row.get::<_, String>(2).unwrap_or_default(),
        content: row.get::<_, String>(3).unwrap_or_default(),
        source: row.get::<_, String>(4).unwrap_or_default(),
        created_at: row.get(5).ok(),
    })
}

// ---------------------------------------------------------------------------
// 中转映射与流水
// ---------------------------------------------------------------------------

pub fn add_relay_mapping(
    db: &Db,
    admin_id: i64,
    admin_message_id: i64,
    user_id: i64,
    user_message_id: i64,
) {
    let now = now();
    let conn = db.lock();
    let _ = conn.execute(
        "INSERT OR REPLACE INTO relay_mappings
             (admin_id, admin_message_id, user_id, user_message_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![admin_id, admin_message_id, user_id, user_message_id, now],
    );
}

pub fn resolve_relay_target(db: &Db, admin_id: i64, admin_message_id: i64) -> Option<i64> {
    let conn = db.lock();
    conn.query_row(
        "SELECT user_id FROM relay_mappings WHERE admin_id = ?1 AND admin_message_id = ?2",
        rusqlite::params![admin_id, admin_message_id],
        |row| row.get(0),
    )
    .ok()
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RelayLogRow {
    pub id: i64,
    pub user_id: i64,
    pub direction: String,
    pub msg_type: String,
    pub preview: String,
    pub created_at: Option<String>,
}

pub fn add_relay_log(db: &Db, user_id: i64, direction: &str, msg_type: &str, preview: &str, admin_id: Option<i64>) {
    let now = now();
    let conn = db.lock();
    let _ = conn.execute(
        "INSERT INTO relay_logs (user_id, direction, msg_type, preview, admin_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![user_id, direction, msg_type, preview, admin_id, now],
    );
}

pub fn list_relay_logs(db: &Db, q: &str, direction: &str) -> Vec<RelayLogRow> {
    let mut sql = String::from(
        "SELECT id, user_id, direction, msg_type, preview, created_at FROM relay_logs",
    );
    let mut conditions: Vec<String> = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let q = q.trim();
    if !q.is_empty() && q.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) {
        let uid: i64 = q.trim_start_matches('-').parse().unwrap_or(-1);
        params.push(Box::new(uid));
        conditions.push(format!("user_id = ?{}", params.len()));
    }
    if direction == "in" || direction == "out" {
        params.push(Box::new(direction.to_string()));
        conditions.push(format!("direction = ?{}", params.len()));
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    sql.push_str(" ORDER BY id DESC LIMIT 300");
    let conn = db.lock();
    let mut stmt = conn.prepare(&sql).unwrap();
    let rows = stmt
        .query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), |row| {
            Ok(RelayLogRow {
                id: row.get(0)?,
                user_id: row.get(1)?,
                direction: row.get::<_, String>(2).unwrap_or_default(),
                msg_type: row.get::<_, String>(3).unwrap_or_default(),
                preview: row.get::<_, String>(4).unwrap_or_default(),
                created_at: row.get(5).ok(),
            })
        })
        .unwrap();
    rows.flatten().collect()
}

// ---------------------------------------------------------------------------
// 审计
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
pub struct AuditRow {
    pub id: i64,
    pub event: String,
    pub user_id: Option<i64>,
    pub detail: String,
    pub created_at: Option<String>,
}

pub fn audit(db: &Db, event: &str, user_id: Option<i64>, detail: &str) {
    let now = now();
    let conn = db.lock();
    let _ = conn.execute(
        "INSERT INTO audit_logs (event, user_id, detail, created_at) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![event, user_id, detail, now],
    );
}

pub fn list_audit(db: &Db, q: &str) -> Vec<AuditRow> {
    let conn = db.lock();
    let q = q.trim();
    let digit_only = !q.is_empty() && q.trim_start_matches('-').chars().all(|c| c.is_ascii_digit());
    let (sql, param): (&str, Option<String>) = if digit_only {
        ("SELECT id, event, user_id, detail, created_at FROM audit_logs WHERE user_id = ?1 ORDER BY id DESC LIMIT 300",
         Some(q.trim_start_matches('-').parse::<i64>().map(|v| v.to_string()).unwrap_or_default()))
    } else if !q.is_empty() {
        ("SELECT id, event, user_id, detail, created_at FROM audit_logs WHERE event LIKE ?1 OR detail LIKE ?1 ORDER BY id DESC LIMIT 300",
         Some(format!("%{q}%")))
    } else {
        ("SELECT id, event, user_id, detail, created_at FROM audit_logs ORDER BY id DESC LIMIT 300", None)
    };
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(sql) {
        let rows = if let Some(param) = param {
            stmt.query_map(rusqlite::params![param], map_audit).unwrap()
        } else {
            stmt.query_map([], map_audit).unwrap()
        };
        for entry in rows.flatten() {
            out.push(entry);
        }
    }
    out
}

fn map_audit(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuditRow> {
    Ok(AuditRow {
        id: row.get(0)?,
        event: row.get::<_, String>(1).unwrap_or_default(),
        user_id: row.get(2).ok(),
        detail: row.get::<_, String>(3).unwrap_or_default(),
        created_at: row.get(4).ok(),
    })
}

// ---------------------------------------------------------------------------
// 面板登录码
// ---------------------------------------------------------------------------

pub fn issue_panel_login(db: &Db, token_hash: &str, expires_minutes: i64, telegram_id: Option<i64>) {
    let now = now();
    let expires = (chrono::Utc::now() + chrono::Duration::minutes(expires_minutes))
        .naive_utc()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let conn = db.lock();
    let _ = conn.execute(
        "INSERT INTO panel_logins (token_hash, expires_at, telegram_id, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![token_hash, expires, telegram_id, now],
    );
}

/// 消费一次性登录码：有效则标记已用并返回 true。
pub fn consume_panel_login(db: &Db, token_hash: &str) -> bool {
    let now = now();
    let conn = db.lock();
    let affected = conn
        .execute(
            "UPDATE panel_logins SET used_at = ?2
             WHERE token_hash = ?1 AND used_at IS NULL AND expires_at > ?2",
            rusqlite::params![token_hash, now],
        )
        .unwrap_or(0);
    affected > 0
}

// ---------------------------------------------------------------------------
// 运行时设置（settings 表，JSON 值，覆盖默认）
// ---------------------------------------------------------------------------

pub fn settings_defaults() -> serde_json::Value {
    serde_json::json!({
        "captcha_length": 5,
        "captcha_option_count": 6,
        "captcha_timeout_minutes": 10,
        "captcha_max_attempts": 3,
        "captcha_case_insensitive": true,
        "link_block": true,
        "ad_keywords": [
            "t\\.me/", "telegram\\.me/", "网赚", "兼职", "日入过?千", "招代理",
            "色情", "约炮", "博彩", "赌博", "下注", "盘口", "出售.*(账号|手机卡|流量卡)"
        ],
        "rate_limit_pending": 5,
        "notify_admin_blacklist": true,
        "notify_admin_captcha": false,
        "require_username": false,
        "captcha_prompt": "🚫 为防止广告机器人骚扰，请识别图片中的 {length} 位字符，并点击下方对应的按钮完成验证",
        "verified_text": "✅ 验证成功，现在可以和管理员正常对话了",
        "welcome_text": "你好 {name}！\n我是客服机器人，发送任意消息开始对话。\n首次联系需要先通过人机验证。"
    })
}

pub fn get_settings(db: &Db) -> serde_json::Value {
    let mut merged = settings_defaults();
    let map = merged.as_object_mut().expect("默认设置必须是对象");
    let conn = db.lock();
    if let Ok(mut stmt) = conn.prepare("SELECT key, value FROM settings") {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) {
            for (key, value) in rows.flatten() {
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&value) {
                    map.insert(key, parsed);
                }
            }
        }
    }
    merged
}

pub fn set_settings(db: &Db, updates: &serde_json::Value) {
    let Some(map) = updates.as_object() else { return };
    let defaults = settings_defaults();
    let conn = db.lock();
    for (key, value) in map {
        if defaults.get(key).is_none() {
            continue; // 未知键忽略
        }
        let serialized = value.to_string();
        let _ = conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, serialized],
        );
    }
}

pub fn reset_settings(db: &Db) {
    let conn = db.lock();
    let _ = conn.execute("DELETE FROM settings", []);
}

// ---------------------------------------------------------------------------
// 统计
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct DashboardStats {
    pub users: i64,
    pub verified: i64,
    pub pending: i64,
    pub banned: i64,
    pub relayed: i64,
    pub today_in: i64,
    pub today_out: i64,
    pub today_bans: i64,
    pub today_verified: i64,
}

pub fn dashboard_stats(db: &Db) -> DashboardStats {
    let today = chrono::Utc::now().naive_utc().format("%Y-%m-%d").to_string();
    let today_start = format!("{today} 00:00:00");
    let conn = db.lock();
    let scalar = |sql: &str, params: &[&dyn rusqlite::types::ToSql]| -> i64 {
        conn.query_row(sql, params, |row| row.get::<_, i64>(0)).unwrap_or(0)
    };
    DashboardStats {
        users: scalar("SELECT COUNT(*) FROM users", &[]),
        verified: scalar("SELECT COUNT(*) FROM users WHERE status = 'verified'", &[]),
        pending: scalar("SELECT COUNT(*) FROM users WHERE status = 'pending'", &[]),
        banned: scalar("SELECT COUNT(*) FROM users WHERE status = 'blacklisted'", &[]),
        relayed: scalar("SELECT COUNT(*) FROM relay_logs", &[]),
        today_in: scalar(
            "SELECT COUNT(*) FROM relay_logs WHERE direction = 'in' AND created_at >= ?1",
            &[&today_start],
        ),
        today_out: scalar(
            "SELECT COUNT(*) FROM relay_logs WHERE direction = 'out' AND created_at >= ?1",
            &[&today_start],
        ),
        today_bans: scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE event IN ('blacklist', 'auto_blacklist_ad', 'auto_blacklist_captcha') AND created_at >= ?1",
            &[&today_start],
        ),
        today_verified: scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE event = 'verified' AND created_at >= ?1",
            &[&today_start],
        ),
    }
}

pub fn stats_summary(db: &Db) -> (i64, i64, i64, i64, i64) {
    let conn = db.lock();
    let scalar = |sql: &str| -> i64 {
        conn.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap_or(0)
    };
    (
        scalar("SELECT COUNT(*) FROM users"),
        scalar("SELECT COUNT(*) FROM users WHERE status = 'verified'"),
        scalar("SELECT COUNT(*) FROM users WHERE status = 'pending' AND verify_token != ''"),
        scalar("SELECT COUNT(*) FROM blacklist"),
        scalar("SELECT COUNT(*) FROM relay_logs"),
    )
}

// ---------------------------------------------------------------------------
// 用户列表（面板）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
pub struct PanelUser {
    pub id: i64,
    pub first_name: String,
    pub username: String,
    pub status: String,
    pub has_session: bool,
    pub message_count: i64,
    pub last_seen_at: Option<String>,
}

pub fn list_users(db: &Db, q: &str, status: &str) -> Vec<PanelUser> {
    let mut sql = String::from(
        "SELECT id, first_name, username, status, verify_token != '', message_count, last_seen_at FROM users",
    );
    let mut conditions: Vec<String> = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let q = q.trim();
    if !q.is_empty() {
        if q.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) {
            params.push(Box::new(q.trim_start_matches('-').parse::<i64>().unwrap_or(-1)));
            conditions.push(format!("id = ?{}", params.len()));
        } else {
            let like = format!("%{q}%");
            params.push(Box::new(like));
            conditions.push(format!("(first_name LIKE ?{n} OR username LIKE ?{n})", n = params.len()));
        }
    }
    if matches!(status, "pending" | "verified" | "blacklisted") {
        params.push(Box::new(status.to_string()));
        conditions.push(format!("status = ?{}", params.len()));
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    sql.push_str(" ORDER BY last_seen_at DESC LIMIT 300");
    let conn = db.lock();
    let mut stmt = conn.prepare(&sql).unwrap();
    let rows = stmt
        .query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), |row| {
            Ok(PanelUser {
                id: row.get(0)?,
                first_name: row.get::<_, String>(1).unwrap_or_default(),
                username: row.get::<_, String>(2).unwrap_or_default(),
                status: row.get::<_, String>(3).unwrap_or_default(),
                has_session: row.get::<_, bool>(4).unwrap_or(false),
                message_count: row.get::<_, i64>(5).unwrap_or(0),
                last_seen_at: row.get(6).ok(),
            })
        })
        .unwrap();
    rows.flatten().collect()
}

pub fn user_exists(db: &Db, user_id: i64) -> bool {
    get_user(db, user_id).is_some()
}
