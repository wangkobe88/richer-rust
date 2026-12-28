# 点位模式类型（patternType）

## 概念

一个买入点位 = **盘面类型（tokenType）** + **点位模式类型（patternType）** + **其它要求**。

- 盘面类型 = `config/token-lifecycle/default.json` 定义的生命周期类别（`tokenType`）。
- 点位模式类型 = `config/pattern-types/default.json` 定义，每条模式有 `id / label / shortLabel / family / color / description / condition`。
  `condition` 是一段 ConditionEvaluator 因子表达式（不得引用 `tokenType`）；买入腿条件应包含对应模式表达式子串
  （`buy condition = tokenType 子句 AND patternType 表达式 AND 其它要求`）。
- 其它要求 = 连续可交易时长、`uniqueTraderCount`、`tailBuy*`、`famousBuySharePct` 等非模式子句。

## 默认模式（`config/pattern-types/default.json`）

| id | 名称 | 短名 | 覆盖买腿 |
|---|---|---|---|
| `shrink_pullback_stabilize` | 缩量下跌企稳 | 企稳 | P20~24、P30~34 |
| `downtrend_small_rebound` | 下跌后小反弹 | 小反弹 | P25~29、P35~39 |
| `early_mm_shallow_wash_reversal` | 早段做市币首波浅洗翻阳确认 | 早段翻阳 | P40 |
| `hl2_higher_low` | 深回撤二波 Higher-Low | HL2二波 | P42~44 |
| `hot_uptrend_pullback` | 高热做市币上涨回调 | 高热回调 | 单腿测试包 `trading-standard-rsi-v1-hot-pullback`（v1）/ `-hot-pullback-hold`（v2 加低位站稳≥3s）P45（非主包） |

## 实现

- 定义/编译/分类：`rust/crates/richer-strategy/src/strategy/pattern_type.rs`
  - `compile_pattern_type_config`：解析配置、编译表达式并校验未知因子 / 禁止 `tokenType`；版本号 `PAT-<hash>`。
  - `classify_for_leg(leg_condition, factors)`：优先用触发腿条件串中**唯一命中的模式 `condition` 子串**判定
    （避免多模式表达式在因子表上偶然同时成立）；否则按配置顺序对因子快照求值。
- 引擎/回测：买入信号 metadata 写 `patternType = {id,label,shortLabel,family,color,version}`。
  - 实时/虚拟：`richer-engine/src/abstract/buy_path.rs`；默认配置由 `richer-cli` 读取 `config/pattern-types/default.json` 注入。
  - 回测：`richer-backtest/src/backtest_runtime.rs`；`richer-cli` 回测初始化注入。
- Web API：`/api/experiment/:id/token-lifecycle` 与 `/api/token-lifecycle` 响应新增
  `patternTypes` / `patternTypesVersion` / `patternFallbackLabel` / `patternPoints`。
  - `patternPoints` = 该 token 的 BUY 信号点位模式点（`t/signalId/action/patternType/tokenType/strategyName/reason`）。
  - 新信号读 `metadata.patternType`；旧信号用 `metadata.trendFactors` 快照按模式表达式回溯分类。
  - 全局路由无 `experiment` 时取该 token 最近一条 BUY 信号所在实验；`?experiment=<id>` 限定实验。
  - 同响应新增 `patternEvalFrames` / `patternEvalPoints`：**全生命周期逐区块评估当前配置全部 patternType 表达式**的命中点（`t/blockNumber/patternType/tokenType`；不依赖信号行、不落库）。
    - 实现 `richer-backtest::pattern_scan::scan_pattern_frames`：按链上真序把该 token 全量 ticks 喂 FA（`process_tick`，尘 tick 门限 0.001 与回测 dustTickGate 同款；加载 `config/rosters` 文件名单），每个区块收盘帧（末笔非尘 tick 时刻）构造因子表 + 注入合成因子（RSI 快照/派生键/由生命周期段推导的 `tradableAgeSec`·`tradableTotalSec`·`outOfTradableSec`），逐条求值 `PatternTypeConfig::matching_patterns`（不短路）；`patternEvalFrames`=被评估的区块帧数。
    - 配置每次请求经 WebFs 现读 `config/pattern-types/default.json`（热生效：新增/修改一条 patternType 刷新页面即可看到，无需重启 web/重跑引擎/重跑回填）。
- 页面：「代币生命周期类别与核心指标」图（信号页 `experiment_signals.js` 与 ticks 页 `token-ticks.js`）：
  - 色带上方 ◆ 菱形 = 买入信号点位模式点（颜色=模式配置色，带短名标签）；◆ 上方新增 **逐帧命中轨道**（每个当前窗口内有命中的 patternType 一条 5px 轨道，● 圆点=该区块帧表达式命中；0 命中模式不占轨道）；
  - 图例追加 `◆ 模式名（买入信号 · 点位模式）`、配置里每个 patternType 的 `● 模式名（逐帧命中 N 帧）`（全生命周期计数，0 命中同样列出）；悬停显示逐帧命中模式/时间/区块/当时盘面/模式定义（以及原 BUY 信号点位信息）；
  - 图下新增「点位模式列表（pattern Type · 买入信号）」与「点位模式逐帧命中（全生命周期逐区块评估）」两张表（后者超 2000 帧显式标注仅列前 2000）。

## 单测

- `cargo test -p richer-strategy --lib pattern_type --offline`
  - 默认配置编译、5 个模式与 v39 买腿映射全覆盖（每条买腿恰命中 1 个模式；`hot_uptrend_pullback` 不覆盖主包任何旧腿）；
  - 因子表分类 + 腿条件子串优先级；未知因子 / tokenType 引用拒绝。
- `cargo test -p richer-web --test w6_server --offline`
  - 生命周期 API 返回 patternTypes/patternPoints；旧信号按 trendFactors 回溯、新信号读 metadata.patternType。

- `cargo test -p richer-cli --test hot_pullback_pack_spec --offline`
  - 单腿候选包 `trading-standard-rsi-v1-hot-pullback`：validate_pack 通过、1 买腿（P45，条件含 `hot_uptrend_pullback` 表达式子串）+ 23 卖腿。
