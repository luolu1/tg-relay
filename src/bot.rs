use std::sync::Arc;

use teloxide::prelude::*;
use teloxide::types::{
    CallbackQuery, InlineKeyboardButton, InlineKeyboardMarkup, InputFile, Message, ParseMode,
};
use tracing::{error, info};

use crate::captcha::{
    captcha_code, captcha_option_matches, captcha_options, new_session_token, render_captcha,
    sha256_hex,
};
use crate::config::config;
use crate::db;
use crate::settings_ext::SettingsExt;
use crate::state::State;

const LINK_RE: &str =
    r"(https?://|www\.|t\.me/|telegram\.me/|@[A-Za-z0-9_]{4,})";
const USER_ID_RE: &str = r"来自用户 (\d+)";

pub fn looks_like_ad(settings: &serde_json::Value, text: &str) -> Option<String> {
    let content = text.trim();
    if content.is_empty() {
        return None;
    }
    for kw in settings.str_list("ad_keywords") {
        let pattern = match regex_lite::Regex::new(&kw) {
            Ok(re) => re,
            Err(_) => match regex_lite::Regex::new(&regex_lite::escape(&kw)) {
                Ok(re) => re,
                Err(_) => continue,
            },
        };
        if let Some(found) = pattern.find(content) {
            return Some(found.as_str().to_string());
        }
    }
    None
}

pub fn contains_link(text: &str) -> bool {
    regex_lite::Regex::new(LINK_RE)
        .map(|re| re.is_match(text))
        .unwrap_or(false)
}

fn display_name(msg: &Message) -> String {
    msg.from
        .as_ref()
        .map(|user| {
            let mut name = user.first_name.clone();
            if let Some(last) = &user.last_name {
                let last = last.trim();
                if !last.is_empty() {
                    name = format!("{} {}", name.trim(), last);
                }
            }
            if name.trim().is_empty() {
                user.username.clone().unwrap_or_else(|| user.id.to_string())
            } else {
                name
            }
        })
        .unwrap_or_else(|| "未知用户".into())
}

fn msg_text(msg: &Message) -> String {
    msg.text().map(str::to_string).unwrap_or_default()
}

fn content_kind(msg: &Message) -> &'static str {
    if msg.text().is_some() { "text" }
    else if msg.photo().is_some() { "photo" }
    else if msg.video().is_some() { "video" }
    else if msg.document().is_some() { "document" }
    else if msg.audio().is_some() { "audio" }
    else if msg.voice().is_some() { "voice" }
    else if msg.animation().is_some() { "animation" }
    else if msg.video_note().is_some() { "video_note" }
    else if msg.sticker().is_some() { "sticker" }
    else { "other" }
}

fn has_caption_media(msg: &Message) -> bool {
    matches!(
        content_kind(msg),
        "photo" | "video" | "document" | "audio" | "voice" | "animation" | "video_note"
    )
}

fn preview(msg: &Message) -> String {
    if let Some(text) = msg.text() {
        return text.chars().take(500).collect();
    }
    let caption = msg.caption().map(|c| c.chars().take(480).collect::<String>());
    match caption {
        Some(c) => format!("[{}] {}", content_kind(msg), c),
        None => format!("[{}]", content_kind(msg)),
    }
}

// ---------------------------------------------------------------------------
// 中转
// ---------------------------------------------------------------------------

const SEPARATOR: &str = "──────────────";

/// 用户消息 → 管理员。单条消息（文本合并头部，媒体 caption 带头部）。
pub async fn relay_to_admins(bot: &Bot, state: &Arc<State>, msg: &Message, user_id: i64) {
    let name = db::get_user(&state.db, user_id)
        .map(|u| u.first_name)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| display_name(msg));
    let header = format!("📩 来自用户 {user_id} ({name})");

    for admin_id in &config().admin_ids {
        let admin_id = *admin_id;
        let result = async {
            if msg.text().is_some() {
                let text = format!("{header}\n{SEPARATOR}\n{}", msg.text().unwrap_or_default());
                let sent = bot
                    .send_message(ChatId(admin_id), text)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<i64, String>(sent.id.0 as i64)
            } else if has_caption_media(msg) {
                let caption = match msg.caption() {
                    Some(c) => format!("{header}\n{c}"),
                    None => header.clone(),
                };
                let caption: String = caption.chars().take(1024).collect();
                let sent = bot
                    .copy_message(ChatId(admin_id), msg.chat.id, msg.id)
                    .caption(caption)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<i64, String>(sent.0 as i64)
            } else {
                let sent = bot
                    .copy_message(ChatId(admin_id), msg.chat.id, msg.id)
                    .await
                    .map_err(|e| e.to_string())?;
                let sent_id: i64 = sent.0 as i64;
                bot.send_message(ChatId(admin_id), format!("👆 来自用户 {user_id} ({name})"))
                    .reply_parameters(teloxide::types::ReplyParameters::new(teloxide::types::MessageId(sent_id as i32)))
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<i64, String>(sent_id)
            }
        }
        .await;

        match result {
            Ok(sent_id) => {
                db::add_relay_mapping(&state.db, admin_id, sent_id, user_id, msg.id.0 as i64);
            }
            Err(err) => error!("转发给管理员 {admin_id} 失败: {err}"),
        }
    }

    db::add_relay_log(&state.db, user_id, "in", content_kind(msg), &preview(msg), None);
}

/// 管理员回复 → 用户。
pub async fn relay_to_user(bot: &Bot, state: &Arc<State>, msg: &Message, user_id: i64) {
    if let Err(err) = bot.copy_message(ChatId(user_id), msg.chat.id, msg.id).await {
        error!("发送给用户 {user_id} 失败: {err}");
        let _ = bot
            .send_message(msg.chat.id, format!("⚠️ 发送失败：{err}"))
            .await;
        return;
    }
    db::add_relay_log(
        &state.db,
        user_id,
        "out",
        content_kind(msg),
        &preview(msg),
        Some(msg.chat.id.0),
    );
}

fn resolve_reply_target(state: &Arc<State>, msg: &Message) -> Option<i64> {
    let reply = msg.reply_to_message()?;
    if let Some(user_id) = db::resolve_relay_target(&state.db, msg.chat.id.0, reply.id.0 as i64) {
        return Some(user_id);
    }
    let text = reply
        .text()
        .map(str::to_string)
        .or_else(|| reply.caption().map(str::to_string))
        .unwrap_or_default();
    regex_lite::Regex::new(USER_ID_RE)
        .ok()
        .and_then(|re| re.captures(&text))
        .and_then(|c| c[1].parse::<i64>().ok())
}

// ---------------------------------------------------------------------------
// 验证码
// ---------------------------------------------------------------------------

/// 发放验证码：图片送达后才写库，避免幽灵会话；换图可保留错误计次。
pub async fn issue_captcha(
    bot: &Bot,
    state: &Arc<State>,
    chat_id: ChatId,
    user_id: i64,
    display_name: &str,
    reset_attempts: bool,
) {
    let settings = db::get_settings(&state.db);
    let length = settings.u64("captcha_length", 5).clamp(3, 8) as usize;
    let option_count = settings.u64("captcha_option_count", 6).clamp(2, 8) as usize;
    let timeout = settings.i64("captcha_timeout_minutes", 10).clamp(1, 1440);
    let token = new_session_token();
    let code = captcha_code(user_id, &token, length);
    let png = render_captcha(&code);
    let prompt = settings
        .str("captcha_prompt")
        .replacen("{length}", &length.to_string(), 1);
    let keyboard = captcha_keyboard(&token, captcha_options(user_id, &token, length, option_count));

    // 旧图的按钮先行失效，避免误点旧图被计次
    if let Some(old_message_id) = db::get_user(&state.db, user_id).and_then(|u| u.captcha_message_id) {
        let _ = bot
            .edit_message_reply_markup(chat_id, teloxide::types::MessageId(old_message_id as i32))
            .await;
    }

    let sent = match bot
        .send_photo(chat_id, InputFile::memory(png).file_name("captcha.png"))
        .caption(prompt)
        .reply_markup(keyboard)
        .await
    {
        Ok(sent) => sent,
        Err(err) => {
            error!("发送验证码失败: {err}");
            return;
        }
    };

    let expires = (chrono::Utc::now() + chrono::Duration::minutes(timeout))
        .naive_utc()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    db::upsert_user(&state.db, user_id, display_name, "");
    db::start_captcha_session(
        &state.db,
        user_id,
        &token,
        &expires,
        reset_attempts,
        Some(sent.id.0 as i64),
    );
    if settings.flag("notify_admin_captcha") {
        for admin_id in &config().admin_ids {
            let _ = bot
                .send_message(
                    ChatId(*admin_id),
                    format!("🤖 新用户触发验证：{user_id} ({display_name})"),
                )
                .await;
        }
    }
    db::audit(&state.db, "captcha_issued", Some(user_id), "");
}

/// 按钮回调数据带会话指纹（token 前缀），旧图按钮点击会被识别为过期而不是计次。
fn captcha_keyboard(token: &str, options: Vec<String>) -> InlineKeyboardMarkup {
    let fingerprint: String = token.chars().take(4).collect();
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    for chunk in options.chunks(2) {
        rows.push(
            chunk
                .iter()
                .map(|option| {
                    InlineKeyboardButton::callback(option.clone(), format!("cap:{fingerprint}:{option}"))
                })
                .collect(),
        );
    }
    InlineKeyboardMarkup::new(rows)
}

/// 处理验证码按钮点击：正确即通过；错误计次并自动换图；旧图按钮不计次。
async fn handle_captcha_callback(bot: &Bot, state: &Arc<State>, query: CallbackQuery) {
    let user_id = query.from.id.0 as i64;
    let data = query.data.clone().unwrap_or_default();
    async fn answer(bot: &Bot, id: String, text: String, alert: bool) {
        let _ = bot.answer_callback_query(id).text(text).show_alert(alert).await;
    }

    let Some(rest) = data.strip_prefix("cap:") else {
        answer(bot, query.id.clone(), "无效操作".into(), false).await;
        return;
    };
    let (fingerprint, choice) = match rest.split_once(':') {
        Some(parts) => parts,
        None => {
            answer(bot, query.id.clone(), "无效操作".into(), false).await;
            return;
        }
    };

    let Some(user) = db::get_user(&state.db, user_id) else {
        answer(bot, query.id.clone(), "请先发送任意消息开始验证".into(), false).await;
        return;
    };
    if user.status == "blacklisted" {
        answer(bot, query.id.clone(), "无权限".into(), false).await;
        return;
    }
    if user.status == "verified" {
        answer(bot, query.id.clone(), "✅ 你已通过验证".into(), false).await;
        return;
    }
    let token = user.verify_token.clone();
    let expired = token.is_empty()
        || user
            .captcha_expires_at
            .as_deref()
            .map(|expires: &str| expires <= db::now().as_str())
            .unwrap_or(true);
    if expired {
        answer(
            bot,
            query.id.clone(),
            "⏳ 验证已过期，请发送任意消息重新获取验证码".into(),
            false,
        )
        .await;
        return;
    }

    let settings = db::get_settings(&state.db);
    let length = settings.u64("captcha_length", 5).clamp(3, 8) as usize;
    let case_insensitive = settings.flag("captcha_case_insensitive");

    // 会话指纹不匹配 → 点击的是旧图按钮，提示但不计次
    if !token.starts_with(fingerprint) {
        answer(
            bot,
            query.id.clone(),
            "该验证码已过期，请查看最新图片".into(),
            false,
        )
        .await;
        return;
    }

    if captcha_option_matches(user_id, &token, length, choice, case_insensitive) {
        db::set_user_status(&state.db, user_id, "verified");
        db::clear_captcha_session(&state.db, user_id);
        db::audit(&state.db, "verified", Some(user_id), "");
        answer(bot, query.id.clone(), "✅ 验证成功".into(), false).await;
        let _ = bot
            .send_message(ChatId(user_id), settings.str("verified_text"))
            .await;
        return;
    }

    let max_attempts = settings.i64("captcha_max_attempts", 3).clamp(1, 10);
    let attempts = db::increment_captcha_attempts(&state.db, user_id);
    if attempts >= max_attempts {
        let reason = format!("验证码连续点击错误 {attempts} 次");
        db::add_blocked_message(
            &state.db,
            user_id,
            "text",
            &format!("[验证码点选] {choice}"),
            "captcha",
        );
        db::blacklist_user(&state.db, user_id, &reason, None);
        db::audit(&state.db, "auto_blacklist_captcha", Some(user_id), &reason);
        answer(
            bot,
            query.id.clone(),
            "❌ 验证失败次数过多，已加入黑名单".into(),
            true,
        )
        .await;
        if settings.flag("notify_admin_blacklist") {
            let name = db::get_user(&state.db, user_id)
                .map(|u| u.first_name)
                .unwrap_or_default();
            for admin_id in &config().admin_ids {
                let _ = bot
                    .send_message(
                        ChatId(*admin_id),
                        format!(
                            "🚫 用户 {user_id} ({name}) 验证码连续点错 {attempts} 次，已自动拉黑"
                        ),
                    )
                    .await;
            }
        }
        return;
    }

    answer(
        bot,
        query.id.clone(),
        format!("❌ 选择错误（{attempts}/{max_attempts}），已换一张新图"),
        true,
    )
    .await;
    let name = db::get_user(&state.db, user_id)
        .map(|u| u.first_name)
        .unwrap_or_default();
    issue_captcha(bot, state, ChatId(user_id), user_id, &name, false).await;
}

// ---------------------------------------------------------------------------
// 命令
// ---------------------------------------------------------------------------

async fn cmd_start(bot: &Bot, state: &Arc<State>, msg: &Message) {
    let Some(from) = msg.from.as_ref() else { return };
    let user_id = from.id.0 as i64;

    if config().is_admin(user_id) {
        let _ = bot
            .send_message(
                msg.chat.id,
                "🛡 你是管理员。\n\
                 • 用户消息会自动中转给你，直接回复即可回信\n\
                 • 回复中转消息发送 /ban /unban /delete 管理\n\
                 • /token 获取 Web 管理面板登录链接\n\
                 • /stats 查看统计",
            )
            .await;
        return;
    }

    let settings = db::get_settings(&state.db);
    let user = db::upsert_user(&state.db, user_id, &display_name(msg), from.username.as_deref().unwrap_or(""));

    match user.status.as_str() {
        "verified" => {
            let _ = bot
                .send_message(msg.chat.id, "✅ 你已通过验证，直接发送消息即可与管理员对话。")
                .await;
        }
        "blacklisted" => {}
        _ => {
            let welcome = settings
                .str("welcome_text")
                .replacen("{name}", from.first_name.as_str(), 1);
            let active_session = !user.verify_token.is_empty()
                && user
                    .captcha_expires_at
                    .as_deref()
                    .map(|expires: &str| expires > db::now().as_str())
                    .unwrap_or(false);
            if active_session {
                let _ = bot
                    .send_message(
                        msg.chat.id,
                        format!("{welcome}\n\n⏳ 验证仍在进行中，请输入当前图片中的字符；如看不清，输错一次会自动换一张新图（错误次数会累计）。"),
                    )
                    .await;
                return;
            }
            let _ = bot.send_message(msg.chat.id, welcome).await;
            issue_captcha(bot, state, msg.chat.id, user_id, &display_name(msg), true).await;
        }
    }
}

async fn cmd_help(bot: &Bot, msg: &Message) {
    let Some(from) = msg.from.as_ref() else { return };
    let text = if config().is_admin(from.id.0 as i64) {
        "管理员命令：\n\
         /token — Web 管理面板登录链接\n\
         /stats — 用户统计\n\
         /id — 查看我的用户 ID\n\n\
         回复中转消息：直接回复=回信 · /ban 拉黑 · /unban 解封 · /delete 删除中转副本"
            .to_string()
    } else {
        "发送任意消息即可与管理员对话（首次需要通过图片验证码）。\n/id 查看你的用户 ID".to_string()
    };
    let _ = bot.send_message(msg.chat.id, text).await;
}

async fn cmd_id(bot: &Bot, msg: &Message) {
    let uid = msg.from.as_ref().map(|u| u.id.0 as i64);
    let _ = bot
        .send_message(
            msg.chat.id,
            format!("🆔 用户 ID: {}\n💬 会话 ID: {}", uid.unwrap_or(0), msg.chat.id.0),
        )
        .await;
}

async fn cmd_stats(bot: &Bot, state: &Arc<State>, msg: &Message) {
    let Some(from) = msg.from.as_ref() else { return };
    if !config().is_admin(from.id.0 as i64) {
        let _ = bot.send_message(msg.chat.id, "⛔ 仅管理员可用").await;
        return;
    }
    let (total, verified, pending, banned, relayed) = db::stats_summary(&state.db);
    let _ = bot
        .send_message(
            msg.chat.id,
            format!(
                "📊 统计\n用户总数：{total}\n已验证：{verified}\n验证中：{pending}\n黑名单：{banned}\n中转消息：{relayed}"
            ),
        )
        .await;
}

async fn cmd_token(bot: &Bot, state: &Arc<State>, msg: &Message) {
    let Some(from) = msg.from.as_ref() else { return };
    let user_id = from.id.0 as i64;
    if !config().is_admin(user_id) {
        let _ = bot.send_message(msg.chat.id, "⛔ 仅管理员可用").await;
        return;
    }
    if !msg.chat.is_private() {
        let _ = bot
            .send_message(msg.chat.id, "🔒 请在私聊中使用 /token，避免链接泄露。")
            .await;
        return;
    }

    let cfg = config();
    let minutes = cfg.login_token_minutes;
    let token = new_panel_token();
    db::issue_panel_login(&state.db, &sha256_hex(&token), minutes, Some(user_id));

    let console = cfg.console_url.clone();
    let url = format!("{console}?token={token}");
    let account = match &from.username {
        Some(username) => format!("{} (@{username})", user_id),
        None => user_id.to_string(),
    };
    let text = format!(
        "账号: {account}\n\
         token: <code>{token}</code>\n\
         控制台: {console}\n\n\
         登录码 {minutes} 分钟内有效，只能使用一次。"
    );
    let button_url: url::Url = url.parse().expect("控制台 URL 必须合法");
    let keyboard = InlineKeyboardMarkup::new([[InlineKeyboardButton::url(
        "🌐 访问控制台",
        button_url,
    )]]);
    let _ = bot
        .send_message(msg.chat.id, text)
        .parse_mode(ParseMode::Html)
        .reply_markup(keyboard)
        .link_preview_options(teloxide::types::LinkPreviewOptions { is_disabled: true, url: None, prefer_small_media: false, prefer_large_media: false, show_above_text: false })
        .await;
    info!("管理员 {user_id} 签发了面板登录码");
}

fn new_panel_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// 管理员消息处理
// ---------------------------------------------------------------------------

async fn handle_admin_message(bot: &Bot, state: &Arc<State>, msg: &Message) {
    let Some(reply) = msg.reply_to_message() else {
        let _ = bot
            .send_message(
                msg.chat.id,
                "💡 回复某条用户消息即可把消息发送给对方。\n\
                 命令：回复消息 /ban 拉黑 · /unban 解封 · /delete 删除中转副本\n\
                 其他：/token 打开 Web 面板 · /stats 统计",
            )
            .await;
        return;
    };

    let Some(target_user) = resolve_reply_target(state, msg) else {
        let _ = bot
            .send_message(msg.chat.id, "⚠️ 无法识别该消息对应的用户（不是机器人中转的消息）")
            .await;
        return;
    };

    let text = msg_text(msg).trim().to_lowercase();

    if text == "/delete" || text == "/del" {
        match bot.delete_message(msg.chat.id, reply.id).await {
            Ok(_) => {
                let _ = bot
                    .send_message(msg.chat.id, "✅ 已删除中转副本（用户私聊内的原消息无法删除）")
                    .await;
            }
            Err(err) => {
                let _ = bot.send_message(msg.chat.id, format!("❌ 删除失败: {err}")).await;
            }
        }
        return;
    }

    if text == "/ban" {
        let operator = msg.from.as_ref().map(|u| u.id.0 as i64).unwrap_or(0);
        let reason = format!("管理员 {operator} 手动拉黑");
        db::blacklist_user(&state.db, target_user, &reason, Some(operator));
        db::audit(&state.db, "blacklist", Some(target_user), &reason);
        let _ = bot.send_message(msg.chat.id, format!("🚫 用户 {target_user} 已拉黑")).await;
        return;
    }

    if text == "/unban" {
        db::unblacklist_user(&state.db, target_user);
        db::audit(&state.db, "unblacklist", Some(target_user), "");
        let _ = bot
            .send_message(msg.chat.id, format!("✅ 用户 {target_user} 已解除拉黑，可重新验证"))
            .await;
        return;
    }

    relay_to_user(bot, state, msg, target_user).await;
}

// ---------------------------------------------------------------------------
// 用户消息处理（状态机）
// ---------------------------------------------------------------------------

async fn handle_user_message(bot: &Bot, state: &Arc<State>, msg: &Message) {
    let Some(from) = msg.from.as_ref() else { return };
    if from.is_bot {
        return;
    }
    let user_id = from.id.0 as i64;
    let settings = db::get_settings(&state.db);
    let user = db::upsert_user(&state.db, user_id, &display_name(msg), from.username.as_deref().unwrap_or(""));

    if user.status == "blacklisted" {
        let text = msg_text(msg);
        let caption = msg.caption().map(str::to_string).unwrap_or_default();
        let content = if text.is_empty() { caption } else { text };
        db::add_blocked_message(&state.db, user_id, content_kind(msg), &content, "after_ban");
        return;
    }

    if user.status != "verified" {
        let content = msg_text(msg);
        let caption = msg.caption().map(str::to_string).unwrap_or_default();
        let text = if content.is_empty() { caption } else { content };
        let mut hit = looks_like_ad(&settings, &text);
        if hit.is_none() && settings.flag("link_block") && contains_link(&text) {
            hit = Some("链接".into());
        }
        if let Some(found) = hit {
            let reason = format!("验证前发送广告内容: {found}");
            db::add_blocked_message(&state.db, user_id, content_kind(msg), &text, "ad");
            db::blacklist_user(&state.db, user_id, &reason, None);
            db::audit(&state.db, "auto_blacklist_ad", Some(user_id), &reason);
            let _ = bot
                .send_message(
                    msg.chat.id,
                    "🚫 检测到广告内容，已拒绝服务并加入黑名单。如有误判请联系管理员。",
                )
                .await;
            if settings.flag("notify_admin_blacklist") {
                for admin_id in &config().admin_ids {
                    let _ = bot
                        .send_message(
                            ChatId(*admin_id),
                            format!(
                                "🚫 用户 {user_id} ({}) 验证前发送广告（命中：{found}），已自动拉黑\n内容：{}",
                                user.first_name,
                                preview(msg)
                            ),
                        )
                        .await;
                }
            }
            return;
        }

        if settings.flag("require_username") && from.username.is_none() {
            let _ = bot
                .send_message(msg.chat.id, "⚠️ 请先在 Telegram 设置用户名（username）后再联系。")
                .await;
            return;
        }
    }

    if user.status == "verified" {
        db::increment_message_count(&state.db, user_id);
        relay_to_admins(bot, state, msg, user_id).await;
        return;
    }

    if !user.verify_token.is_empty() {
        let expired = user
            .captcha_expires_at
            .as_deref()
            .map(|expires: &str| expires <= db::now().as_str())
            .unwrap_or(true);
        if expired {
            issue_captcha(bot, state, msg.chat.id, user_id, &display_name(msg), true).await;
            return;
        }
        let count = db::increment_pending_messages(&state.db, user_id);
        let limit = settings.i64("rate_limit_pending", 5).clamp(1, 50);
        if count <= limit {
            let _ = bot
                .send_message(
                    msg.chat.id,
                    "⚠️ 请识别图片中的字符，并点击图片下方对应的按钮完成验证。",
                )
                .await;
        }
        return;
    }

    issue_captcha(bot, state, msg.chat.id, user_id, &display_name(msg), true).await;
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

pub async fn run_bot(state: Arc<State>) {
    let bot = Bot::new(config().bot_token.clone());

    let handler_state = state.clone();
    let message_handler = teloxide::prelude::Update::filter_message().endpoint(
        move |bot: Bot, msg: Message| {
            let state = handler_state.clone();
            async move {
                if !msg.chat.is_private() {
                    return Ok(());
                }
                let text = msg_text(&msg);
                let command = text
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .trim_start_matches('/')
                    .split('@')
                    .next()
                    .unwrap_or_default()
                    .to_lowercase();
                match command.as_str() {
                    "start" => cmd_start(&bot, &state, &msg).await,
                    "help" => cmd_help(&bot, &msg).await,
                    "id" => cmd_id(&bot, &msg).await,
                    "stats" => cmd_stats(&bot, &state, &msg).await,
                    "token" | "panel_token" => cmd_token(&bot, &state, &msg).await,
                    _ => {
                        if config().is_admin(msg.chat.id.0) {
                            handle_admin_message(&bot, &state, &msg).await;
                        } else {
                            handle_user_message(&bot, &state, &msg).await;
                        }
                    }
                }
                respond(())
            }
        },
    );

    let callback_state = state.clone();
    let callback_handler =
        teloxide::prelude::Update::filter_callback_query().endpoint(
            move |bot: Bot, query: CallbackQuery| {
                let state = callback_state.clone();
                async move {
                    if !query.data.as_deref().unwrap_or_default().starts_with("cap:") {
                        let _ = bot.answer_callback_query(query.id.clone()).await;
                        return respond(());
                    }
                    handle_captcha_callback(&bot, &state, query).await;
                    respond(())
                }
            },
        );

    let handler = dptree::entry()
        .branch(message_handler)
        .branch(callback_handler);

    let mut dispatcher = Dispatcher::builder(bot, handler)
        .enable_ctrlc_handler()
        .build();

    let sweep_state = state.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            ticker.tick().await;
            let count = db::sweep_expired_captchas(&sweep_state.db);
            if count > 0 {
                info!("已重置 {count} 个超时验证会话");
            }
        }
    });

    dispatcher.dispatch().await;
}

