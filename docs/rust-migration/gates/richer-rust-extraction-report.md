# richer-rust 独立项目迁移报告（2026-12-26）

> 用户指令：「长期共存两台代码始终都不对，还是在 `/Users/nobody1/Desktop/Codes/` 下面新建一个 `richer-rust`，把 rust 相关的实现全部迁移过去，作为一个完整的项目，包括前后端网站，必要的记忆信息，Agent 配置等等，需要完整自洽，当然代码也需要同步到 github」。

## 1. 结果

- 新项目：`/Users/nobody1/Desktop/Codes/richer-rust`（GitHub：`wangkobe88/richer-rust`，main）
- 源仓库：`/Users/nobody1/Desktop/Codes/richer-js`（保留为旧 JS / legacy 归档；本次不删除其内容）
- 新仓库只保留 **Rust 实现 + 现役前端网站 + 配置/数据/脚本/文档/Agent 配置**；旧 JS 运行时（`legacy/js/runtime`、`main.js`、`src/run-engine.js`、`src/web-server.js`、`legacy/js/test`、`legacy/js/scripts-tmp`）**未迁移**，继续留在 `richer-js`。
- 构建缓存：`rust/target -> /Users/nobody1/Library/Caches/richer-rust-target`（外置符号链接，避免 iCloud 同步 10GB target；`.gitignore` 忽略 `rust/target`）。

## 2. 迁入内容

| 目录 / 文件 | 内容 |
|---|---|
| `rust/` | Cargo workspace（11 crates：core/config/supabase/strategy/fa/analysis/backtest/engine/collector/web/cli）+ `fixtures/`（766+ 小 fixtures）+ `Cargo.toml`/`Cargo.lock` |
| `bin/` | `richer-cli`、`richer-web` 启动包装器 |
| `src/web/static/`、`src/web/templates/` | 现役前后端网站资产（Rust `richer-web` 原样服务；测试读取此路径） |
| `src/**`（24 个 JS 文件） | **仅 frozen JS oracle 源快照**：Rust parity 测试读取文本/哈希（`wallet_profile_scoring`、`fa_shared_constants`、`buy_point_ops`、`pool-discovery`、fixtures source scan）；不是可运行 JS 引擎/运行时 |
| `config/` | `default.json`、`rosters/**`、`strategy-packs/**`、`token-lifecycle/default.json`、`narrative-engine.json`、knowledge、news-watchlist、`.env.example`（本机 `config/.env` 未入库、已复制本地） |
| `migrations/` | 18 个历史 SQL DDL 留档（已从 `.gitignore` 移除 `migrations/`，纳入版本库） |
| `scripts/` | 工具包装脚本、回归数据（buy-point/cheat-detection/golden-dog/narrative 等）、`scripts/lib/`、`scripts/rust-parity/` 等 |
| `plugins/` | Agent 配置：`strategy-loop/agents`、`rust-migration/agents`、playbooks、脚本 |
| `docs/` | 全部文档（策略/案例台账、`docs/rust-migration/**` 规格/Gate 报告/矩阵、`agent-playbooks/`、runbook） |
| `strategy-loop-runs/` | Agent Team 运行记录存档（686 tracked files） |
| `package.json` / `package-lock.json` | Rust 项目脚本（build:rust / test / web / engine / backtest）+ JS agent 工具依赖清单；移除 legacy JS 脚本 |
| `CLAUDE.md` / `README.md` | 新仓库定位与使用入口；旧 JS 模块说明指向 `richer-js` |

## 3. Agent 工具对旧 JS 的解耦

原 `plugins/strategy-loop/scripts/` 部分脚本 require 旧 JS 模块，已在 richer-rust 内改为本地轻量 helper（不依赖 legacy 运行时）：

- `scripts/lib/db-manager.cjs`（通用 Supabase 客户端封装，自 `legacy/js/runtime/src/services/dbManager.js` 复制）
- `scripts/lib/experiment-stats-service.cjs`（仅依赖上述 db-manager）
- `scripts/lib/registry-info.cjs` + `scripts/lib/fp-arm-meta.json`：读取 `docs/rust-migration/pointtype-arm-matrix.json` 提供 `POINT_TYPES` / 版本 `PT333` / `SPT8` / `FP183` / gateCount 119 / activationOnly 117 / armMeta
- 已更新 `analyze-windows`、`case-inspect`、`live-status`、`golden-block-scan`、`golden-shape-scan`、`analyze-sell`、`gate-review`、`inspect-baseline`、`prepare-worktree`、`ab-cycle`；其它 `plugins/strategy-loop/scripts` 均 `node --check` 通过。

## 4. 验证

- `cargo test --manifest-path rust/Cargo.toml --workspace --offline`：**243 个 test result 行全部 `ok`，0 failed**（含 `fa_shared_constants_parity`、`wallet_profile_scoring_parity` sourceSha256、`richer-web` 模板/static 测试、collector e2e fixtures 等）。
- `scripts/lib/registry-info.cjs`：`PT333 SPT8 FP183 29 119 117` 与矩阵一致。
- 10 个修改的 Agent 脚本 + 2 个 helper `node --check` 通过。
- Rust release 二进制已随外置 target 保留：`rust/target/release/{richer-cli,richer-web}`。
- 本地 Rust Web 可从新仓库启动（`--repo-root /Users/nobody1/Desktop/Codes/richer-rust`，127.0.0.1:3010）。

## 5. 未迁移 / 保留在 richer-js

- `legacy/**`（旧 JS 封存运行时、旧 JS 单测 475 文件、零引用 tmp 脚本 584）
- `main.js`、`src/run-engine.js`、`src/web-server.js` 拒绝型 shim
- `test/`（旧 JS 测试；新仓库以 cargo 测试为准）
- `legacy/js/runtime` 旧 JS 引擎/采集器/分析/叙事/news-monitor 等实现
- `legacy/js/runtime/src/web/{static,templates}` 为原仓库链接；新仓库直接持有现役 `src/web/{static,templates}` 副本
- 原仓库其他历史/旧文件保持不动（作为 legacy 归档）。

## 6. GitHub 同步

- 新仓库 `wangkobe88/richer-rust`（public）以全新初始提交同步（迁移基线：`richer-js` main `ae06d3ab3`）。
- 远端地址：`https://github.com/wangkobe88/richer-rust.git`。
