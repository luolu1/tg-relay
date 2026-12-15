use std::sync::Arc;

use image::GenericImageView;

use tg_relay::captcha::{captcha_code, new_session_token, render_captcha, sha256_hex};
use tg_relay::db::{self, blacklist_user, get_user, issue_panel_login, consume_panel_login, get_settings, set_settings, start_captcha_session, increment_captcha_attempts};
use tg_relay::state::State;
use tg_relay::bot::{contains_link, looks_like_ad};

const TOLERENCE: u32 = 20;

static INIT: std::sync::Once = std::sync::Once::new();

/// 所有测试共用隔离环境：无论哪个测试先触发全局 config()/db() 初始化，
/// 都指向 /tmp 测试库，避免污染生产 data/tgrelay.db。
fn test_env() {
    INIT.call_once(|| {
        std::env::set_var("BOT_TOKEN", "test-token");
        std::env::set_var("ADMIN_IDS", "100,200");
        std::env::set_var("DB_PATH", "/tmp/opencode/tgrelay-test.db");
        let _ = std::fs::remove_file("/tmp/opencode/tgrelay-test.db");
        let _ = std::fs::remove_file("/tmp/opencode/tgrelay-test.db-wal");
        let _ = std::fs::remove_file("/tmp/opencode/tgrelay-test.db-shm");
    });
}


fn char_margins(png: &[u8]) -> (i64, i64, i64, i64) {
    let img = image::load_from_memory(png).unwrap();
    let (w, h) = img.dimensions();
    let rgba = img.to_rgba8();
    let mut min_x = w as i64;
    let mut max_x = -1i64;
    let mut min_y = h as i64;
    let mut max_y = -1i64;
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let [r, g, b, _] = pixel.0;
        if (r as i32 + g as i32 + b as i32) / 3 < 120
            && (i32::abs(r as i32 - g as i32) > 40 || i32::abs(g as i32 - b as i32) > 40)
        {
            min_x = min_x.min(x as i64);
            max_x = max_x.max(x as i64);
            min_y = min_y.min(y as i64);
            max_y = max_y.max(y as i64);
        }
    }
    (min_x, w as i64 - max_x - 1, min_y, h as i64 - max_y - 1)
}

#[test]
fn captcha_code_is_deterministic() {
    test_env();
    let token = new_session_token();
    assert_eq!(captcha_code(42, &token, 5), captcha_code(42, &token, 5));
    assert_ne!(captcha_code(42, &token, 5), captcha_code(42, &new_session_token(), 5));
    assert_eq!(captcha_code(42, &token, 5).len(), 5);
}

#[test]
fn captcha_layout_centered_with_margin() {
    test_env();
    for _ in 0..3 {
        let code = captcha_code(7, &new_session_token(), 5);
        let png = render_captcha(&code);
        assert!(png.len() > 3000, "PNG 太小: {}", png.len());
        let (l, r, t, b) = char_margins(&png);
        assert!(l >= TOLERENCE as i64, "左留白 {l}");
        assert!(r >= TOLERENCE as i64, "右留白 {r}");
        assert!(t >= 14, "上留白 {t}");
        assert!(b >= 14, "下留白 {b}");
    }
}

#[test]
fn captcha_options_are_deterministic_and_contain_answer() {
    test_env();
    use tg_relay::captcha::{captcha_code, captcha_option_matches, captcha_options};

    let token = new_session_token();
    let length = 5;
    let options = captcha_options(42, &token, length, 6);
    assert_eq!(options.len(), 6);
    let mut unique = options.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 6, "选项不允许重复");
    let answer = captcha_code(42, &token, length);
    assert!(options.contains(&answer), "选项必须包含正确答案");
    assert_eq!(options, captcha_options(42, &token, length, 6), "选项生成必须确定");

    assert!(captcha_option_matches(42, &token, length, &answer, true));
    assert!(captcha_option_matches(42, &token, length, &answer.to_lowercase(), true));
    assert!(!captcha_option_matches(42, &token, length, &answer.to_lowercase(), false));
    let wrong = options.iter().find(|o| **o != answer).unwrap();
    assert!(!captcha_option_matches(42, &token, length, wrong, true));
    assert!(!captcha_option_matches(43, &token, length, &answer, true), "换用户答案应不同");
}

#[test]
fn sha256_hex_is_stable() {
    test_env();
    assert_eq!(sha256_hex("abc").len(), 64);
    assert_eq!(sha256_hex("abc"), sha256_hex("abc"));
}

#[test]
fn link_detection() {
    test_env();
    assert!(contains_link("看这个 http://spam.example"));
    assert!(contains_link("加我 t.me/spammer"));
    assert!(contains_link("联系 @ad_bot"));
    assert!(contains_link("www.foo.com 了解一下"));
    assert!(!contains_link("普通文本消息"));
}

#[test]
fn ad_rules_hit_and_miss() {
    test_env();
    let settings = db::settings_defaults();
    assert!(looks_like_ad(&settings, "最新网赚项目私聊").is_some());
    assert!(looks_like_ad(&settings, "加我 t.me/spam").is_some());
    assert!(looks_like_ad(&settings, "你好，请问怎么续费").is_none());
}

fn test_state() -> Arc<State> {
    test_env();
    db::init_schema();
    State::new()
}

#[test]
fn db_state_machine_and_settings_and_logins() {
    test_env();
    let state = test_state();

    // 拉黑 / 解封
    blacklist_user(&state.db, 777, "测试拉黑", None);
    assert_eq!(get_user(&state.db, 777).unwrap().status, "blacklisted");
    db::unblacklist_user(&state.db, 777);
    assert_eq!(get_user(&state.db, 777).unwrap().status, "pending");

    // 验证计次跨换图保留，累计不丢失
    db::upsert_user(&state.db, 888, "Wei", "wei");
    start_captcha_session(&state.db, 888, "tok", "2099-01-01 00:00:00", true, Some(1));
    assert_eq!(increment_captcha_attempts(&state.db, 888), 1);
    start_captcha_session(&state.db, 888, "tok2", "2099-01-01 00:00:00", false, Some(2));
    assert_eq!(get_user(&state.db, 888).unwrap().captcha_attempts, 1);
    assert_eq!(increment_captcha_attempts(&state.db, 888), 2);
    assert_eq!(increment_captcha_attempts(&state.db, 888), 3);

    // 一次性登录码
    issue_panel_login(&state.db, &sha256_hex("secret-token"), 15, Some(100));
    assert!(consume_panel_login(&state.db, &sha256_hex("secret-token")));
    assert!(!consume_panel_login(&state.db, &sha256_hex("secret-token")), "登录码只能使用一次");
    assert!(!consume_panel_login(&state.db, &sha256_hex("wrong")));

    // 拦截消息写入与每用户上限
    db::add_blocked_message(&state.db, 888, "text", "广告内容网赚", "ad");
    db::add_blocked_message(&state.db, 888, "text", "拉黑后消息1", "after_ban");
    for i in 0..30 {
        db::add_blocked_message(&state.db, 888, "text", &format!("后续 {i}"), "after_ban");
    }
    let rows = db::list_blocked_messages(&state.db, "");
    let user_rows: Vec<_> = rows.iter().filter(|r| r.user_id == 888).collect();
    assert_eq!(user_rows.len() as i64, 20, "每用户只保留最近 20 条");
    assert!(user_rows.iter().all(|r| r.content != "广告内容网赚"), "最早的两条应被淘汰");
    assert_eq!(user_rows[0].content, "后续 29");
    let found = db::list_blocked_messages(&state.db, "后续 29");
    assert_eq!(found.len(), 1);

    // 设置读写与默认值回落
    let updates = serde_json::json!({"captcha_length": 6, "link_block": false});
    set_settings(&state.db, &updates);
    let values = get_settings(&state.db);
    assert_eq!(values.get("captcha_length").and_then(|v| v.as_i64()), Some(6));
    assert_eq!(values.get("link_block").and_then(|v| v.as_bool()), Some(false));
    assert!(values.get("ad_keywords").is_some(), "未覆盖键保留默认值");
    db::reset_settings(&state.db);
    let values = get_settings(&state.db);
    assert_eq!(values.get("captcha_length").and_then(|v| v.as_i64()), Some(5));
}

#[test]
fn admin_ids_string_parse() {
    let raw = "100, 200,300,,x, 400";
    let ids: Vec<i64> = raw
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<i64>().ok())
        .collect();
    assert_eq!(ids, vec![100, 200, 300, 400]);
}
