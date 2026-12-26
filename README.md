# richer-rust

richer-js 后端的 **Rust 独立项目**（2026-12-26 从 `richer-js` 拆分而来）。

包含：

- `rust/` — Cargo workspace（11 crates：core / config / supabase / strategy / fa / analysis / backtest / engine / collector / web / cli）+ 对拍/回归 fixtures
- `bin/richer-cli`、`bin/richer-web` — Rust 默认入口包装器
- `src/web/static/`、`src/web/templates/` — Web 前后端网站资产（Rust `richer-web` 原样服务）
- `config/` — 配置、名单、策略包快照、token-lifecycle 配置（`.env` 本机文件不入库）
- `migrations/` — 历史 DDL 留档
- `scripts/` — 工具包装脚本、回归集与数据资产
- `plugins/` — Agent Team 配置（strategy-loop / rust-migration）
- `docs/` — 策略/案例台账、Rust 迁移规格与 Gate 报告、Agent playbooks
- `strategy-loop-runs/` — Agent Team 运行产物存档

原 JS 旧版运行时 / oracle / JS 单测留在独立仓库 **`richer-js`**（`/Users/nobody1/Desktop/Codes/richer-js`），本仓库不含 `legacy/` 与 JS 引擎入口。

## 构建与运行

```bash
npm run build:rust          # 或 cargo build --release --offline --manifest-path rust/Cargo.toml -p richer-cli --bin richer-cli -p richer-web --bin richer-web -p richer-collector --bin backfill-token-creates
npm test                    # cargo test --manifest-path rust/Cargo.toml --workspace --offline
bin/richer-cli status
bin/richer-cli --help
npm run web                 # 本地 Web 后端（默认 127.0.0.1:3010；182 禁止启动 web）
```

默认环境变量在 `config/.env`（本机文件，不入库）；模板见 `config/.env.example`。需要 `SUPABASE_URL` / `SUPABASE_SERVICE_KEY`、`ANKR_WS_URL`、`AVE_API_KEY`、`ENCRYPTION_KEY`、`WEB_PORT` 等。

构建缓存 `rust/target` 使用外置符号链接（勿把大构建目录放进 iCloud 同步目录）。

## 目录结构

```
bin/                  Rust CLI / Web 入口
rust/                 Cargo workspace + fixtures
src/web/              前端静态资产 + 模板（Rust web 服务）
config/               配置 / 名单 / 策略包 / token-lifecycle
migrations/           SQL DDL 留档
scripts/              Agent 工具入口、回归数据、rust-parity 工具
plugins/              strategy-loop / rust-migration Agent 配置
docs/                 台账 / rust-migration / playbooks
strategy-loop-runs/   Agent 运行记录
```

## 文档

- 项目规则/机制/红线：`CLAUDE.md`
- Rust 迁移总览与台账：`docs/rust-migration/README.md`
- 拆分报告：`docs/rust-migration/gates/richer-rust-extraction-report.md`
- 原 JS 仓库归档：`/Users/nobody1/Desktop/Codes/richer-js`

> 旧 JS oracle/parity 录制器与 JS 单测不再随本仓库；Rust 测试直接使用 `rust/fixtures/` 与配置/文档快照。
