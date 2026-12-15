# tg-relay

Telegram 双向客服机器人 + Web 管理面板，纯 Rust 实现。

用户私聊机器人 → 图片验证码人机验证 → 消息中转给管理员 → 管理员直接回复即可回信。
内置防广告机器人风控与误封复核，一条二进制文件部署，常驻内存 ~20MB。

## 功能

### 双向中转

- 用户消息单条中转发给管理员（文本合并头部、媒体 caption 带头部，不再出现两条消息）
- 管理员回复任意中转消息即可回信（任意消息类型，消息 ID 映射持久化）
- 回复中转消息执行 `/ban` `/unban` `/delete` 管理用户

### 验证与防广告

- **点选式**图形验证码：识别图片后点击下方正确选项按钮提交（而非输入文字，机器人无法直接文本回复通过）
- 每个验证码配 6 个候选按钮（1 正确 + 5 干扰，HMAC 派生确定性生成），每次刷新重新洗牌
- HMAC 派生答案（重启不失效、库中无明文），逐字符旋转/波浪/噪点，
  字符集剔除易混淆字符（I/O/0/1），字形居中留边不受客户端圆角裁切
- 点错自动换新图，错误次数累计（默认 3 次拉黑）；旧图按钮自动失效且点击不计次；
  验证超时自动重置
- 验证前广告预检：关键词（正则）+ 链接 / @提及 / t.me 拦截，命中即自动拉黑并通知管理员
- 验证期间消息限流、可选强制用户名

### 误封复核

- 「拦截」页记录触发拉黑的消息全文与拉黑后的后续消息（每用户保留 20 条）
- 一键「误封解封」；广告自动拉黑通知附带触发内容预览

### Web 管理面板

- 管理员私聊机器人发送 `/token`，收到账号 + 一次性登录码 + 控制台地址，
  点击「🌐 访问控制台」按钮直达（默认 15 分钟有效、仅可使用一次）
- 页面：总览统计 / 用户管理（验证、重置、拉黑）/ 黑名单 / 消息记录 / 拦截 / 审计日志 / 运行设置
- 设置（验证码参数、候选按钮数量、广告关键词、文案等）保存后实时生效，无需重启

## 技术栈

| 组件 | 选型 |
|---|---|
| 机器人 | teloxide 0.15（长轮询，断线自动重试） |
| Web | axum + minijinja（服务端渲染） |
| 数据库 | SQLite（rusqlite，WAL 模式） |
| 验证码 | ab_glyph 字形渲染 + imageproc 变换 |

## 快速开始

```bash
git clone git@github.com:luolu1/tg-relay.git
cd tg-relay
cp .env.example .env     # 填写 BOT_TOKEN / ADMIN_IDS / CONSOLE_URL / HOST / PORT
make release             # cargo build --release
./target/release/tg-relay
```

Rust 工具链 ≥ 1.75（`rustup` 安装 stable 即可）。

## 配置：.env

```env
BOT_TOKEN=123456789:AAF_your_bot_token_here        # 必填
ADMIN_IDS=7122485076                               # 必填，管理员 Telegram ID（逗号分隔）
CONSOLE_URL=https://your-domain.example.com/console  # 控制台完整地址（/token 按钮指向这里）
HOST=0.0.0.0                                       # Web 监听地址
PORT=8095                                          # Web 监听端口

# 可选（省略用默认值）：
# DB_PATH=data/tgrelay.db      # SQLite 路径
# SESSION_SECRET=change-me     # HMAC 密钥（默认复用 BOT_TOKEN）
# LOGIN_TOKEN_MINUTES=15       # 登录码有效期
```

## 机器人命令

| 命令 | 说明 |
|---|---|
| `/start` | 新用户：欢迎语 + 触发验证码；管理员：功能概览 |
| `/token` | 管理员私聊获取面板登录链接（带访问按钮） |
| `/stats` | 用户与消息统计（管理员） |
| `/id` | 查询用户 / 会话 ID |

## 部署（systemd）

```bash
sudo cp deploy/tg-relay.service /etc/systemd/system/
# 按需修改 unit 中的 WorkingDirectory 与二进制路径
sudo systemctl daemon-reload
sudo systemctl enable --now tg-relay
sudo journalctl -u tg-relay -f
```

反代 HTTPS 参考 `deploy/nginx.conf.example`，CONSOLE_URL 填域名后重启服务。

## 开发

```bash
make check   # cargo check
make test    # 单元测试（验证码布局、防广告规则、状态机、拦截上限、一次性登录码、设置读写）
```

测试自动隔离到 `/tmp` 临时数据库，不会触碰生产数据。

## 安全建议

- `.env` 包含 bot token，已默认 gitignore，请设置 600 权限
- 面板置于 nginx HTTPS 反代之后；登录码短时效、一次性
- bot token 泄露请在 @BotFather 撤销重发并更新 `.env`

## License

MIT
