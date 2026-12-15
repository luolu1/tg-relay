use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Form, Path as AxumPath, Query, RawQuery, State as AxumState};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use minijinja::context;
use serde::Deserialize;

use crate::config::config;
use crate::db::{self};
use crate::state::State;

const SESSION_COOKIE: &str = "panel_session";
const SESSION_TTL: Duration = Duration::from_secs(86400);

// ---------------------------------------------------------------------------
// 会话
// ---------------------------------------------------------------------------

fn current_session(state: &Arc<State>, headers: &HeaderMap) -> Option<String> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    for pair in cookie.split(';') {
        let mut parts = pair.trim().splitn(2, '=');
        if parts.next()? == SESSION_COOKIE {
            let sid = parts.next()?.to_string();
            let sessions = state.sessions.read().ok()?;
            return match sessions.get(&sid) {
                Some(expires) if *expires > Instant::now() => Some(sid),
                _ => None,
            };
        }
    }
    None
}

fn create_session(state: &Arc<State>) -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    let sid: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    if let Ok(mut sessions) = state.sessions.write() {
        sessions.retain(|_, expires| *expires > Instant::now());
        sessions.insert(sid.clone(), Instant::now() + SESSION_TTL);
    }
    sid
}

fn session_cookie_header(sid: &str) -> String {
    format!(
        "{SESSION_COOKIE}={sid}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        SESSION_TTL.as_secs()
    )
}

fn clear_session(state: &Arc<State>, headers: &HeaderMap) {
    if let Some(sid) = current_session(state, headers) {
        if let Ok(mut sessions) = state.sessions.write() {
            sessions.remove(&sid);
        }
    }
}

fn require_session(state: &Arc<State>, headers: &HeaderMap) -> Result<(), Response> {
    if current_session(state, headers).is_none() {
        Err(Redirect::to("/login").into_response())
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 渲染
// ---------------------------------------------------------------------------

fn render(
    state: &Arc<State>,
    template: &str,
    ctx: minijinja::Value,
) -> Response {
    match state.templates.get_template(template) {
        Ok(tpl) => match tpl.render(ctx) {
            Ok(body) => Html(body).into_response(),
            Err(err) => {
                tracing::error!("渲染 {template} 失败: {err}");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        },
        Err(err) => {
            tracing::error!("加载模板 {template} 失败: {err}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn flash_ctx(query: &str) -> (Option<String>, Option<String>) {
    let mut msg = None;
    let mut err = None;
    for pair in query.split('&') {
        let mut parts = pair.splitn(2, '=');
        let key = parts.next().unwrap_or_default();
        let value = parts.next().unwrap_or_default();
        let decoded = urldecode(value);
        if key == "msg" {
            msg = Some(decoded);
        } else if key == "err" {
            err = Some(decoded);
        }
    }
    (msg, err)
}

fn urldecode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() + 1 && i + 2 < bytes.len() + 1 => {
                if i + 2 < bytes.len() {
                    let hex = &raw[i + 1..i + 3];
                    if let Ok(byte) = u8::from_str_radix(hex, 16) {
                        out.push(byte);
                        i += 3;
                        continue;
                    }
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn redirect_flash(path: &str, msg: &str) -> Response {
    if msg.is_empty() {
        Redirect::to(path).into_response()
    } else {
        Redirect::to(&format!("{path}?msg={}", urlencode(msg))).into_response()
    }
}

fn urlencode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 登录
// ---------------------------------------------------------------------------

async fn login_page(
    AxumState(state): AxumState<Arc<State>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if current_session(&state, &headers).is_some() {
        return Redirect::to("/").into_response();
    }
    let (msg, err) = flash_ctx(query.as_deref().unwrap_or_default());
    let error = err.unwrap_or_default();
    let next_url = query_param(query.as_deref().unwrap_or_default(), "next")
        .filter(|s| s.starts_with('/') && !s.starts_with("//"))
        .unwrap_or_else(|| "/".into());
    render(
        &state,
        "login.html",
        context! { error, next_url, msg => msg },
    )
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let mut parts = pair.splitn(2, '=');
        if parts.next()? == key {
            return Some(urldecode(parts.next().unwrap_or_default()));
        }
    }
    None
}

async fn login_submit(
    AxumState(state): AxumState<Arc<State>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    clear_session(&state, &headers);
    let token = form.get("token").map(|s| s.trim().to_string()).unwrap_or_default();
    let next_url = form
        .get("next")
        .cloned()
        .filter(|s| s.starts_with('/') && !s.starts_with("//"))
        .unwrap_or_else(|| "/".into());
    if token.is_empty() {
        return render(
            &state,
            "login.html",
            context! { error => "请输入控制台 Token。", next_url, msg => None::<String> },
        );
    }
    let hash = crate::captcha::sha256_hex(&token);
    if db::consume_panel_login(&state.db, &hash) {
        let sid = create_session(&state);
        let mut response = Redirect::to(&next_url).into_response();
        response
            .headers_mut()
            .insert(header::SET_COOKIE, session_cookie_header(&sid).parse().unwrap());
        response
    } else {
        render(
            &state,
            "login.html",
            context! { error => "登录码无效、已过期或已被使用。", next_url, msg => None::<String> },
        )
    }
}

async fn token_login(
    AxumState(state): AxumState<Arc<State>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let token = params.get("token").map(|s| s.trim().to_string()).unwrap_or_default();
    if token.is_empty() {
        return Redirect::to("/login").into_response();
    }
    let hash = crate::captcha::sha256_hex(&token);
    if !db::consume_panel_login(&state.db, &hash) {
        return render(
            &state,
            "login.html",
            context! {
                error => "登录码无效、已过期或已被使用。",
                next_url => "/",
                msg => None::<String>
            },
        )
    }
    clear_session(&state, &headers);
    let sid = create_session(&state);
    let mut response = Redirect::to("/").into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, session_cookie_header(&sid).parse().unwrap());
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

async fn console_login(
    state: AxumState<Arc<State>>,
    params: Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    token_login(state, params, headers).await
}

async fn logout(
    AxumState(state): AxumState<Arc<State>>,
    headers: HeaderMap,
) -> Response {
    clear_session(&state, &headers);
    let mut response = Redirect::to("/login").into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
            .parse()
            .unwrap(),
    );
    response
}

// ---------------------------------------------------------------------------
// 页面
// ---------------------------------------------------------------------------

async fn dashboard(
    AxumState(state): AxumState<Arc<State>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = require_session(&state, &headers) {
        return response;
    }
    let stats = db::dashboard_stats(&state.db);
    let recent_events = db::list_audit(&state.db, "");
    let recent_events: Vec<_> = recent_events.into_iter().take(12).collect();
    let recent_messages = db::list_relay_logs(&state.db, "", "");
    let recent_messages: Vec<_> = recent_messages.into_iter().take(10).collect();
    let (msg, err) = flash_ctx(query.as_deref().unwrap_or_default());
    render(
        &state,
        "dashboard.html",
        context! {
            path => "/",
            msg, err,
            users => stats.users,
            verified => stats.verified,
            pending => stats.pending,
            banned => stats.banned,
            relayed => stats.relayed,
            today_in => stats.today_in,
            today_out => stats.today_out,
            today_bans => stats.today_bans,
            today_verified => stats.today_verified,
            recent_events, recent_messages,
        },
    )
}

async fn users_page(
    AxumState(state): AxumState<Arc<State>>,
    Query(params): Query<HashMap<String, String>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = require_session(&state, &headers) {
        return response;
    }
    let q = params.get("q").cloned().unwrap_or_default();
    let status = params.get("status").cloned().unwrap_or_default();
    let users = db::list_users(&state.db, &q, &status);
    let count = users.len();
    let (msg, err) = flash_ctx(query.as_deref().unwrap_or_default());
    render(
        &state,
        "users.html",
        context! {
            path => "/users",
            msg, err, users, q, status, count,
            status_labels => serde_json::json!({
                "pending": "待验证",
                "verified": "已验证",
                "blacklisted": "已拉黑",
            }),
        },
    )
}

async fn user_verify(
    AxumState(state): AxumState<Arc<State>>,
    AxumPath(user_id): AxumPath<i64>,
    headers: HeaderMap,
) -> Response {
    if require_session(&state, &headers).is_err() {
        return Redirect::to("/login").into_response();
    }
    if !db::user_exists(&state.db, user_id) {
        return redirect_flash("/users", "用户不存在");
    }
    db::set_user_status(&state.db, user_id, "verified");
    db::audit(&state.db, "manual_verify", Some(user_id), "Web 面板手动通过");
    redirect_flash("/users", &format!("用户 {user_id} 已手动标记为已验证"))
}

async fn user_unverify(
    AxumState(state): AxumState<Arc<State>>,
    AxumPath(user_id): AxumPath<i64>,
    headers: HeaderMap,
) -> Response {
    if require_session(&state, &headers).is_err() {
        return Redirect::to("/login").into_response();
    }
    if !db::user_exists(&state.db, user_id) {
        return redirect_flash("/users", "用户不存在");
    }
    db::set_user_status(&state.db, user_id, "pending");
    db::clear_captcha_session(&state.db, user_id);
    db::audit(&state.db, "manual_unverify", Some(user_id), "Web 面板重置验证");
    redirect_flash("/users", &format!("用户 {user_id} 已重置为待验证"))
}

async fn user_ban(
    AxumState(state): AxumState<Arc<State>>,
    AxumPath(user_id): AxumPath<i64>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if require_session(&state, &headers).is_err() {
        return Redirect::to("/login").into_response();
    }
    if !db::user_exists(&state.db, user_id) {
        return redirect_flash("/users", "用户不存在");
    }
    let reason = form
        .get("reason")
        .cloned()
        .unwrap_or_else(|| "Web 面板手动拉黑".into());
    db::blacklist_user(&state.db, user_id, &reason, None);
    db::audit(&state.db, "blacklist", Some(user_id), &reason);
    redirect_flash("/users", &format!("用户 {user_id} 已拉黑"))
}

async fn user_unban(
    AxumState(state): AxumState<Arc<State>>,
    AxumPath(user_id): AxumPath<i64>,
    headers: HeaderMap,
) -> Response {
    if require_session(&state, &headers).is_err() {
        return Redirect::to("/login").into_response();
    }
    if !db::user_exists(&state.db, user_id) {
        return redirect_flash("/users", "用户不存在");
    }
    db::unblacklist_user(&state.db, user_id);
    db::audit(&state.db, "unblacklist", Some(user_id), "");
    redirect_flash("/users", &format!("用户 {user_id} 已解除拉黑"))
}

async fn blacklist_page(
    AxumState(state): AxumState<Arc<State>>,
    Query(params): Query<HashMap<String, String>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = require_session(&state, &headers) {
        return response;
    }
    let q = params.get("q").cloned().unwrap_or_default();
    let entries = db::list_blacklist(&state.db, &q);
    let (msg, err) = flash_ctx(query.as_deref().unwrap_or_default());
    render(
        &state,
        "blacklist.html",
        context! { path => "/blacklist", msg, err, entries, q },
    )
}

#[derive(Deserialize)]
struct BlacklistAddForm {
    user_id: String,
    reason: String,
}

async fn blacklist_add(
    AxumState(state): AxumState<Arc<State>>,
    headers: HeaderMap,
    Form(form): Form<BlacklistAddForm>,
) -> Response {
    if require_session(&state, &headers).is_err() {
        return Redirect::to("/login").into_response();
    }
    let raw = form.user_id.trim().trim_start_matches('-');
    let Ok(user_id) = raw.parse::<i64>() else {
        return redirect_flash("/blacklist", "用户 ID 必须是数字");
    };
    db::blacklist_user(&state.db, user_id, &form.reason, None);
    db::audit(&state.db, "blacklist", Some(user_id), &form.reason);
    redirect_flash("/blacklist", &format!("用户 {user_id} 已加入黑名单"))
}

async fn blacklist_delete(
    AxumState(state): AxumState<Arc<State>>,
    AxumPath(entry_id): AxumPath<i64>,
    headers: HeaderMap,
) -> Response {
    if require_session(&state, &headers).is_err() {
        return Redirect::to("/login").into_response();
    }
    let entries = db::list_blacklist(&state.db, "");
    let Some(entry) = entries.iter().find(|e| e.id == entry_id) else {
        return redirect_flash("/blacklist", "记录不存在");
    };
    let user_id = entry.user_id;
    db::unblacklist_user(&state.db, user_id);
    redirect_flash("/blacklist", &format!("用户 {user_id} 已解除拉黑"))
}

async fn messages_page(
    AxumState(state): AxumState<Arc<State>>,
    Query(params): Query<HashMap<String, String>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = require_session(&state, &headers) {
        return response;
    }
    let q = params.get("q").cloned().unwrap_or_default();
    let direction = params.get("direction").cloned().unwrap_or_default();
    let messages = db::list_relay_logs(&state.db, &q, &direction);
    let (msg, err) = flash_ctx(query.as_deref().unwrap_or_default());
    render(
        &state,
        "messages.html",
        context! { path => "/messages", msg, err, messages, q, direction },
    )
}

async fn intercepted_page(
    AxumState(state): AxumState<Arc<State>>,
    Query(params): Query<HashMap<String, String>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = require_session(&state, &headers) {
        return response;
    }
    let q = params.get("q").cloned().unwrap_or_default();
    let messages = db::list_blocked_messages(&state.db, &q);
    let (msg, err) = flash_ctx(query.as_deref().unwrap_or_default());
    render(
        &state,
        "intercepted.html",
        context! { path => "/intercepted", msg, err, messages, q },
    )
}

async fn audit_page(
    AxumState(state): AxumState<Arc<State>>,
    Query(params): Query<HashMap<String, String>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = require_session(&state, &headers) {
        return response;
    }
    let q = params.get("q").cloned().unwrap_or_default();
    let entries = db::list_audit(&state.db, &q);
    let (msg, err) = flash_ctx(query.as_deref().unwrap_or_default());
    render(
        &state,
        "audit.html",
        context! { path => "/audit", msg, err, entries, q },
    )
}

async fn settings_page(
    AxumState(state): AxumState<Arc<State>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = require_session(&state, &headers) {
        return response;
    }
    let values = db::get_settings(&state.db);
    let keywords = values
        .get("ad_keywords")
        .map(|v| match v {
            serde_json::Value::Array(items) => items
                .iter()
                .filter_map(|i| i.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            serde_json::Value::String(raw) => raw.clone(),
            _ => String::new(),
        })
        .unwrap_or_default();
    let saved = query_param(query.as_deref().unwrap_or_default(), "saved")
        .map(|v| v == "1")
        .unwrap_or(false);
    let (msg, err) = flash_ctx(query.as_deref().unwrap_or_default());
    render(
        &state,
        "settings.html",
        context! { path => "/settings", msg, err, values, keywords, saved },
    )
}

async fn settings_save(
    AxumState(state): AxumState<Arc<State>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if require_session(&state, &headers).is_err() {
        return Redirect::to("/login").into_response();
    }
    let mut updates = serde_json::Map::new();

    for key in [
        "captcha_length",
        "captcha_option_count",
        "captcha_timeout_minutes",
        "captcha_max_attempts",
        "rate_limit_pending",
    ] {
        if let Some(raw) = form.get(key) {
            if let Ok(value) = raw.trim().parse::<i64>() {
                updates.insert(key.into(), serde_json::json!(value));
            }
        }
    }
    for key in [
        "captcha_case_insensitive",
        "link_block",
        "notify_admin_blacklist",
        "notify_admin_captcha",
        "require_username",
    ] {
        updates.insert(key.into(), serde_json::json!(form.contains_key(key)));
    }
    for key in ["captcha_prompt", "verified_text", "welcome_text"] {
        if let Some(raw) = form.get(key) {
            updates.insert(key.into(), serde_json::json!(raw));
        }
    }
    if let Some(raw) = form.get("ad_keywords") {
        let list: Vec<String> = raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        for line in &list {
            if regex_lite::Regex::new(line).is_err() {
                return redirect_flash("/settings", &format!("关键词不是合法正则：{line}"));
            }
        }
        updates.insert("ad_keywords".into(), serde_json::json!(list));
    }

    let updates = serde_json::Value::Object(updates);
    let length = updates.get("captcha_length").and_then(|v| v.as_i64());
    if let Some(length) = length {
        if !(3..=8).contains(&length) {
            return redirect_flash("/settings", "验证码长度需在 3-8 之间");
        }
    }
    let options = updates.get("captcha_option_count").and_then(|v| v.as_i64());
    if let Some(options) = options {
        if !(2..=8).contains(&options) {
            return redirect_flash("/settings", "候选按钮数量需在 2-8 之间");
        }
    }
    let attempts = updates.get("captcha_max_attempts").and_then(|v| v.as_i64());
    if let Some(attempts) = attempts {
        if !(1..=10).contains(&attempts) {
            return redirect_flash("/settings", "最大尝试次数需在 1-10 之间");
        }
    }
    let timeout = updates.get("captcha_timeout_minutes").and_then(|v| v.as_i64());
    if let Some(timeout) = timeout {
        if !(1..=1440).contains(&timeout) {
            return redirect_flash("/settings", "验证码超时需在 1-1440 分钟之间");
        }
    }
    let rate = updates.get("rate_limit_pending").and_then(|v| v.as_i64());
    if let Some(rate) = rate {
        if !(1..=50).contains(&rate) {
            return redirect_flash("/settings", "待验证限流需在 1-50 之间");
        }
    }

    db::set_settings(&state.db, &updates);
    db::audit(&state.db, "settings_update", None, "");
    redirect_flash("/settings", "设置已保存")
}

async fn settings_reset(
    AxumState(state): AxumState<Arc<State>>,
    headers: HeaderMap,
) -> Response {
    if require_session(&state, &headers).is_err() {
        return Redirect::to("/login").into_response();
    }
    db::reset_settings(&state.db);
    db::audit(&state.db, "settings_reset", None, "");
    redirect_flash("/settings", "已恢复默认设置")
}

async fn healthz() -> impl IntoResponse {
    "ok"
}

async fn favicon() -> Response {
    match tokio::fs::read("static/favicon.svg").await {
        Ok(body) => Response::builder()
            .header(header::CONTENT_TYPE, "image/svg+xml")
            .body(axum::body::Body::from(body))
            .unwrap(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

// ---------------------------------------------------------------------------
// 路由
// ---------------------------------------------------------------------------

pub fn router(state: Arc<State>) -> Router {
    let static_files =
        tower_http::services::ServeDir::new("static").append_index_html_on_directories(false);

    Router::new()
        .route("/", get(dashboard))
        .route("/login", get(login_page).post(login_submit))
        .route("/logout", post(logout))
        .route("/token", get(token_login))
        .route("/console", get(console_login))
        .route("/users", get(users_page))
        .route("/users/{user_id}/verify", post(user_verify))
        .route("/users/{user_id}/unverify", post(user_unverify))
        .route("/users/{user_id}/ban", post(user_ban))
        .route("/users/{user_id}/unban", post(user_unban))
        .route("/blacklist", get(blacklist_page))
        .route("/blacklist/add", post(blacklist_add))
        .route("/blacklist/{entry_id}/delete", post(blacklist_delete))
        .route("/messages", get(messages_page))
        .route("/intercepted", get(intercepted_page))
        .route("/audit", get(audit_page))
        .route("/settings", get(settings_page).post(settings_save))
        .route("/settings/reset", post(settings_reset))
        .route("/healthz", get(healthz))
        .route("/favicon.svg", get(favicon))
        .nest_service("/static", static_files)
        .with_state(state)
}

pub async fn run_web(state: Arc<State>) {
    let app = router(state);
    let bind = config().panel_bind();
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .unwrap_or_else(|err| panic!("监听 {bind} 失败: {err}"));
    tracing::info!("Web 面板监听 http://{bind}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("Web 服务异常退出");
}
