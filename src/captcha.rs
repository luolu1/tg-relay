use ab_glyph::Font;
use hmac::{Hmac, Mac};
use image::imageops::overlay;
use image::{ImageBuffer, Rgba, RgbaImage};
use imageproc::drawing::{draw_filled_rect_mut, draw_line_segment_mut};
use imageproc::geometric_transformations::{rotate_about_center, Interpolation};
use imageproc::rect::Rect;
use rand::Rng;
use sha2::Sha256;

use crate::config::config;

pub const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

const FONT_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
    "/usr/share/fonts/truetype/freefont/FreeSansBold.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
];

fn load_font() -> Option<ab_glyph::FontArc> {
    for path in FONT_CANDIDATES {
        if let Ok(data) = std::fs::read(path) {
            if let Ok(font) = ab_glyph::FontArc::try_from_vec(data) {
                return Some(font);
            }
        }
    }
    None
}

fn digest(user_id: i64, token: &str, label: &str) -> [u8; 32] {
    let secret = config().session_secret.as_bytes();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC 接受任意长度密钥");
    mac.update(format!("{label}:{user_id}:{token}").as_bytes());
    mac.finalize().into_bytes().into()
}

fn code_from(digest: &[u8], length: usize) -> String {
    (0..length)
        .map(|i| CHARSET[(digest[i] % CHARSET.len() as u8) as usize] as char)
        .collect()
}

/// 验证码答案：HMAC(user_id + 会话令牌) 派生，重启不失效、数据库不存明文。
pub fn captcha_code(user_id: i64, token: &str, length: usize) -> String {
    code_from(&digest(user_id, token, "captcha"), length)
}

/// 按钮候选码：正确答案 + HMAC 派生的干扰项，顺序同样由 HMAC 决定。
pub fn captcha_options(user_id: i64, token: &str, length: usize, count: usize) -> Vec<String> {
    use rand::seq::SliceRandom;
    use rand::SeedableRng;

    let count = count.clamp(2, 8);
    let mut options = vec![captcha_code(user_id, token, length)];
    let mut index = 0;
    while options.len() < count {
        let option = code_from(&digest(user_id, token, &format!("captcha-option:{index}")), length);
        if !options.contains(&option) {
            options.push(option);
        }
        index += 1;
    }
    let seed = digest(user_id, token, "captcha-order");
    let mut rng = rand::rngs::StdRng::from_seed(seed);
    options.shuffle(&mut rng);
    options
}

/// 用户点选的选项是否与当前会话答案一致。
pub fn captcha_option_matches(
    user_id: i64,
    token: &str,
    length: usize,
    choice: &str,
    case_insensitive: bool,
) -> bool {
    let expected = captcha_code(user_id, token, length);
    let choice = choice.trim();
    if case_insensitive {
        choice.eq_ignore_ascii_case(&expected)
    } else {
        choice == expected
    }
}

pub fn new_session_token() -> String {
    let mut bytes = [0u8; 16];
    use rand::RngCore;
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 渲染验证码 PNG：字符居中排布、四周留边、逐字符旋转/波浪/噪点。
pub fn render_captcha(code: &str) -> Vec<u8> {
    let font = load_font();
    let mut rng = rand::thread_rng();

    let (width, height) = (320u32, 130u32);
    let (margin_x, margin_y) = (34i64, 20i64);
    let content_w = width as i64 - margin_x * 2;
    let content_h = height as i64 - margin_y * 2;

    let bg = Rgba([rng.gen_range(232..=244), rng.gen_range(232..=244), rng.gen_range(232..=244), 255u8]);
    let mut image = RgbaImage::from_pixel(width, height, bg);

    for _ in 0..6 {
        let x0 = rng.gen_range((margin_x - 10).max(0)..(width as i64 - margin_x));
        let y0 = rng.gen_range((margin_y - 6).max(0)..(height as i64 - margin_y));
        let shade = rng.gen_range(210..=238);
        draw_filled_rect_mut(
            &mut image,
            Rect::at(x0 as i32, y0 as i32).of_size(
                rng.gen_range(30..=80),
                rng.gen_range(8..=30),
            ),
            Rgba([shade, shade, shade, 255]),
        );
    }

    for _ in 0..6 {
        let color = rng.gen_range(140..=200);
        let color = Rgba([color, color, color, 255]);
        let x0 = rng.gen_range(6.0f32..(width as f32 - 120.0));
        let y0 = rng.gen_range(6.0f32..(height as f32 - 70.0));
        let x1 = x0 + rng.gen_range(60.0..160.0);
        let y1 = y0 + rng.gen_range(20.0..60.0);
        draw_line_segment_mut(&mut image, (x0, y0), (x1, y1), color);
    }

    let n = code.chars().count().max(1) as i64;
    let slot_w = content_w as f64 / n as f64;
    let base_size = (content_h as f64 * 0.60)
        .min(slot_w * 0.86)
        .clamp(22.0, 54.0) as f32;

    for (index, ch) in code.chars().enumerate() {
        let size = base_size * rng.gen_range(0.94..=1.08);
        let layer_side = (size * 2.0).ceil() as u32;
        let mut layer = RgbaImage::new(layer_side, layer_side);

        if let Some(font) = &font {
            let glyph = font.glyph_id(ch).with_scale(size);
            if let Some(outlined) = font.outline_glyph(glyph) {
                let color = Rgba([
                    rng.gen_range(15..=95),
                    rng.gen_range(15..=95),
                    rng.gen_range(15..=95),
                    255,
                ]);
                let bounds = outlined.px_bounds();
                let bw = (bounds.max.x - bounds.min.x).ceil() as i32;
                let bh = (bounds.max.y - bounds.min.y).ceil() as i32;
                let off_x = (layer_side as i32 - bw) / 2 - bounds.min.x as i32;
                let off_y = (layer_side as i32 - bh) / 2 - bounds.min.y as i32;
                outlined.draw(|x, y, coverage| {
                    let alpha = (coverage * 255.0) as u8;
                    if alpha > 8 {
                        let px = x as i32 + off_x;
                        let py = y as i32 + off_y;
                        if px >= 0 && py >= 0 && (px as u32) < layer_side && (py as u32) < layer_side {
                            layer.put_pixel(
                                px as u32,
                                py as u32,
                                Rgba([color[0], color[1], color[2], alpha]),
                            );
                        }
                    }
                });
            }
        } else {
            // 无字体环境：画实心块占位（极少发生）
            let half = layer_side / 2;
            draw_filled_rect_mut(
                &mut layer,
                Rect::at(half as i32 - 10, half as i32 - 10)
                    .of_size(20.max(1), 20),
                Rgba([40, 40, 40, 255]),
            );
        }

        let angle = rng.gen_range(-30.0f32..30.0f32).to_radians();
        let rotated = rotate_about_center(
            &layer,
            angle,
            Interpolation::Bilinear,
            Rgba([0, 0, 0, 0]),
        );

        let slot_center_x = margin_x as f64 + (index as f64 + 0.5) * slot_w
            + rng.gen_range(-3.0..=3.0);
        let wave = rng.gen_range(-7.0..=7.0);
        let paste_x = (slot_center_x - rotated.width() as f64 / 2.0) as i64;
        let paste_y = (height as f64 / 2.0 + wave - rotated.height() as f64 / 2.0) as i64;
        overlay(&mut image, &rotated, paste_x.max(0), paste_y.max(0));
    }

    for _ in 0..rng.gen_range(400..=650) {
        let x = rng.gen_range(0..width) as u32;
        let y = rng.gen_range(0..height) as u32;
        let dot = rng.gen_range(0..=200);
        image.put_pixel(x, y, Rgba([dot, dot, dot, 255]));
    }

    let rgb = ImageBuffer::from_fn(width, height, |x, y| {
        let p = image.get_pixel(x, y);
        image::Rgb([p[0], p[1], p[2]])
    });
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(rgb)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("PNG 编码失败");
    out
}

pub fn sha256_hex(data: &str) -> String {
    use sha2::Digest;
    let digest = Sha256::digest(data.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}
