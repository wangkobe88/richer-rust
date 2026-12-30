# 点位模式类型（patternType）

## 概念

- **买入点位** = **盘面类型（tokenType）** + **点位模式类型（patternType）** + **其它要求**。
- **卖出点位**（基于卖腿，如 RSI 卖腿）= **点位模式类型（patternType）** + **其它要求**（如 `profitPercent` 利润门槛；卖腿没有 tokenType 维度）。

- 盘面类型 = `config/token-lifecycle/default.json` 定义的生命周期类别（`tokenType`）。
- 点位模式类型 = `config/pattern-types/default.json` 定义：买入模式在 `patterns`，卖出模式在 `sellPatterns`；每条模式有 `id / label / shortLabel / family / color / description / condition`（卖出模式另有 `legNames` 绑定卖腿名、`otherRequirements` 展示说明、`requiresPosition` 标记）。
  `condition` 是一段 ConditionEvaluator 因子表达式（不得引用 `tokenType`）；买入腿条件应包含对应模式表达式子串
  （`buy condition = tokenType 子句 AND patternType 表达式 AND 其它要求`）；卖出腿条件 = `patternType 表达式 AND 其它要求`
  （如 RSI 卖腿的 `profitPercent >= 6/8/15` 利润门槛归入其它要求，不写进 patternType 表达式，这样全生命周期无持仓逐帧扫描也能看到可卖点位）。
- 其它要求 = 买入侧的连续可交易时长、`uniqueTraderCount`、`tailBuy*`、`famousBuySharePct` 等；卖出侧的 `profitPercent` 利润门槛等。

## 默认模式（`config/pattern-types/default.json`）

| id | 名称 | 短名 | 覆盖买腿 |
|---|---|---|---|
| `shrink_pullback_stabilize` | 缩量下跌企稳 | 企稳 | P20~24、P30~34 |
| `downtrend_small_rebound` | 下跌后小反弹 | 小反弹 | P25~29、P35~39 |
| `early_mm_shallow_wash_reversal` | 早段做市币首波浅洗翻阳确认 | 早段翻阳 | P40 |
| `hl2_higher_low` | 深回撤二波 Higher-Low | HL2二波 | P42~44 |
| `hot_uptrend_pullback` | 高热做市币上涨回调 | 高热回调 | 主包 P45（v40 落定，condition=低位站稳≥3s + peakMcapBnb≤30）；单腿测试包 `trading-standard-rsi-v1-hot-pullback`（v1）/ `-hot-pullback-hold`（v2）/ `-hold-mcap30`（v3） |
| `low_rsi_absorption` | 低位买盘承接 | 低位承接 | 主包 v58 P49（r4 条件）：点位要求=RSI 低位（rsiLife≤45）+ 自最高价回撤≥40% + 近30s不涨（chg30Pct≤0）+ 近4s买额≥0.05B 且占近10s总成交≥10% + 当块卖盘占比≤55% 且无捆绑砸盘；tokenType/连续可交易≥12s/首块买供<8.5/notorious<2.4/tradesNetBuyShortWinBnb>0.16 归买腿其它要求；候选包 `trading-standard-rsi-v1-p49-r4` 与主包 P49 逐字一致 |

### 卖出点位模式（`sellPatterns`）

| id | 名称 | 短名 | 覆盖卖腿 / 其它要求 |
|---|---|---|---|
| `rsi_exhaust_reversal` | 上涨后缩量反转（RSI 回落） | RSI反转 | `rsiExhaustReversal`（其它要求 `profitPercent >= 6` / `blockVolShrinkPct <= 65`）、`rsiExhaustLateReversal`（其它要求 `profitPercent >= 15`） |
| `rsi_exhaust_stall` | 上涨后缩量滞涨（RSI 高位） | RSI滞涨 | `rsiExhaustStall`（其它要求 `profitPercent >= 8`） |

卖出点位模式表达式只保留卖点形态（如 `tradedBlkChg10Pct / blockVolShrinkPct / priceVsPrevBlockClosePct / rsiLife / curBlockSellSharePct`），
`profitPercent` 利润门槛与分支更严格的量能子句属于「其它要求」；`legNames` 用于卖信号严格腿绑定分类（止损腿不会被因子同形误标）。
图表配色按买卖方向区分色系：**买入点位模式用红色紫色系**（企稳 `#f43f5e` / 小反弹 `#c084fc` / 早段翻阳 `#e879f9` / HL2二波 `#fb7185` / 高热回调 `#a855f7`），**卖出点位模式用蓝绿色系**（reversal `#14b8a6` / stall `#38bdf8`）。

## 实现

- 定义/编译/分类：`rust/crates/richer-strategy/src/strategy/pattern_type.rs`
  - `compile_pattern_type_config`：解析配置、编译表达式并校验未知因子 / 禁止 `tokenType`；版本号 `PAT-<hash>`。
  - `classify_for_leg(leg_condition, factors)`：优先用触发腿条件串中**唯一命中的模式 `condition` 子串**判定
    （避免多模式表达式在因子表上偶然同时成立）；否则按配置顺序对因子快照求值。
- 引擎/回测：买入信号 metadata 写 `patternType = {id,label,shortLabel,family,color,version}`；卖出信号 metadata 写 `patternType = {id,label,shortLabel,family,color,version,side:'sell'}`（仅命中 `sellPatterns` 的卖腿，普通止损腿不写）。
  - 实时/虚拟：`richer-engine/src/abstract/buy_path.rs`（买）/ `sell_path.rs`（卖）；默认配置由 `richer-cli` 读取 `config/pattern-types/default.json` 注入。
  - 回测：`richer-backtest/src/backtest_runtime.rs`（买/卖）；`richer-cli` 回测初始化注入。
  - 卖出分类严格腿绑定：`classify_sell_for_leg(leg_name, leg_condition, factors)` 先按 `legNames` 精确匹配卖腿名，再按腿条件串的模式子串唯一命中；不做因子兜底。
- Web API：`GET /api/pattern-types` 返回买卖模式定义（`version/fallbackLabel/patterns/sellPatterns`，卖出模式含 `legNames`；每次请求现读配置=热生效），供信号卡「买入条件配置 / 卖出条件配置」按 patternType 拆解展示。
  - 信号页信号卡（`experiment_signals.js`）：买信号「📋 买入条件配置（点位模式版）」拆成 **盘面类型 tokenType 子句 + 点位模式 patternType（名称/id/表达式+因子 chips）+ 其它要求（去掉 tokenType 子句与模式表达式后的剩余子句）**，原始 FA 因子表达式折叠在 `<details>` 内；无模式/拆不开时回落原表达式。卖信号命中卖出模式（`metadata.patternType` 或物化卖腿包内 `name` 匹配 `legNames`，RSI 分支 B 阈值差靠腿名绑定）时显示「点位模式 patternType 表达式 + 其它要求」，原始卖腿条件折叠在 `<details>` 内。
- Web API：`/api/experiment/:id/token-lifecycle` 与 `/api/token-lifecycle` 响应新增
  `patternTypes` / `patternTypesVersion` / `patternFallbackLabel` / `patternPoints`，
  以及卖出侧 `sellPatternTypes` / `sellPatternPoints` / `sellPatternEvalFrames` / `sellPatternEvalPoints`。
  - `patternPoints` = 该 token 的 BUY 信号点位模式点（`t/signalId/action/patternType/tokenType/strategyName/reason`）；`sellPatternPoints` = SELL 信号点位模式点（另带 `profitPercent`）。
  - 新买信号读 `metadata.patternType`；旧买信号用 `metadata.trendFactors` 快照按模式表达式回溯分类；新卖信号读 `metadata.patternType`（side=sell），旧卖信号按 `strategyName` / `reason` 匹配卖出模式 `legNames`。
  - 全局路由无 `experiment` 时取该 token 最近一条 BUY 信号所在实验；`?experiment=<id>` 限定实验。
  - 同响应新增 `patternEvalFrames` / `patternEvalPoints`（买入）与 `sellPatternEvalFrames` / `sellPatternEvalPoints`（卖出，`side:'sell'`）：**全生命周期逐区块评估当前配置全部买/卖 patternType 表达式**的命中点（`t/blockNumber/patternType/tokenType`；不依赖信号行、不落库；`requiresPosition` 的卖出模式跳过逐帧扫描）。
    - 实现 `richer-backtest::pattern_scan::scan_pattern_frames`：按链上真序把该 token 全量 ticks 喂 FA（`process_tick`，尘 tick 门限 0.001 与回测 dustTickGate 同款；加载 `config/rosters` 文件名单），每个区块收盘帧（末笔非尘 tick 时刻）构造因子表 + 注入合成因子（RSI 快照/派生键/由生命周期段推导的 `tradableAgeSec`·`tradableTotalSec`·`outOfTradableSec`），逐条求值 `PatternTypeConfig::matching_patterns`（不短路）；`patternEvalFrames`=被评估的区块帧数。
    - 配置每次请求经 WebFs 现读 `config/pattern-types/default.json`（热生效：新增/修改一条 patternType 刷新页面即可看到，无需重启 web/重跑引擎/重跑回填）。
- 页面：「代币生命周期类别与核心指标」图（信号页 `experiment_signals.js` 与 ticks 页 `token-ticks.js`）：
  - 色带上方 ◆ 菱形 = 买入信号点位模式点；第一行上方 ▼ 倒三角 = 卖出信号点位模式点（颜色=模式配置色，带短名标签）；上方新增 **逐帧命中轨道**（买卖各命中模式一条 5px 轨道，● 圆点=该区块帧表达式命中；0 命中模式不占轨道）；
  - 图例追加 `◆ 模式名（买入信号 · 点位模式）`、`▼ 模式名（卖出信号 · 点位模式）`、买卖配置里每个 patternType 的 `● 模式名（买入/卖出逐帧命中 N 帧）`（全生命周期计数，0 命中同样列出）；悬停显示逐帧命中模式/时间/区块/当时盘面/模式定义/其它要求（以及信号点位信息）；
  - 图下「点位模式列表（pattern Type · 买入/卖出信号）」与「点位模式逐帧命中（全生命周期逐区块评估 · 买入/卖出）」两张表（后者带方向列，超 2000 帧显式标注仅列前 2000）。
  - **X 轴垂直对齐主散点图**：生命周期图 X 轴 min/max 直接取主图 x scale 最终范围，绘图区左右边界取主图 `chartArea.left` / `chart.width - chartArea.right` 补到外框内边距（`#lifecycle-chart-pad`），同一时刻在两图落在同一像素列（主图未就绪时回落原窗口口径；窗口 resize 防抖重绘重对齐）。

## 单测

- `cargo test -p richer-strategy --lib pattern_type --offline`
  - 默认配置编译、9 个买入模式；主包 12 条买腿（v64 停用 P46 后）映射全覆盖（每条买腿恰命中 1 个模式：P20~P44 命中原 4 模式、P45 `hot_uptrend_pullback`、P47 `early_point_pullback`、P48 `cold_absorption_rebound`、P49 `low_rsi_absorption`；`lowcap_rsi_pullback` 模式定义保留供历史信号分类，v64 主包已不含 P46 买腿）；候选包 `trading-standard-rsi-v1-p49-r4` 的 P49 与主包 P49 命中同一模式；
  - 2 个 RSI 卖出模式与 v39 三条 RSI 卖腿映射全覆盖（其他卖腿/止损腿不命中）、严格腿绑定、requiresPosition 跳过逐帧扫描、其它要求字段；
  - 因子表分类 + 腿条件子串优先级；未知因子 / tokenType 引用 / 买卖 id 重复拒绝。
- `cargo test -p richer-web --test w6_server --offline`
  - 生命周期 API 返回 patternTypes/patternPoints；旧信号按 trendFactors 回溯、新信号读 metadata.patternType。

- `cargo test -p richer-cli --test hot_pullback_pack_spec --offline`
  - 单腿候选包 `trading-standard-rsi-v1-hot-pullback-hold-mcap30`：validate_pack 通过、1 买腿（P45，条件含 `hot_uptrend_pullback` 表达式子串）+ 23 卖腿；主包 P45 同样含该表达式。
