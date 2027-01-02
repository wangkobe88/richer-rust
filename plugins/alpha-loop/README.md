# alpha-loop（交易策略算法持续改进 Agent Team）

从训练集/回测/虚拟交易出发，**每轮并行扫描四类问题**持续改进买入因子/模型与买卖策略的 Agent Team。核心闭环：

```
四类问题并行扫描（每轮强制全覆盖，不只看损失票）：
  ① bad_buy     买错了/买到差票（已买入劣质票的事前可识别因子/模型/门层缺口）
  ② missed_good 没买上好票/漏买（token_profiles 非流水盘系列健康票 + 最高涨幅较大 + 增长较持续非尖峰 + 可行入场时点，零买入或买晚少赚：触发/模型分/门层/延迟/覆盖）
  ③ sold_early  卖早了/卖飞（卖后继续涨、部分卖过早：逐腿 + 卖后路径反事实）
  ④ sold_late   卖晚了/回吐（峰值利润回吐、亏损拖长：止损/断流/确认窗/卖门/优先级）
  → Lead 汇总 triage（共性/冲突/交接）
  → 因子架构（优先复用/修正现有 FA 键；语义不足才新增）或卖侧候选设计
  → skeptic pre 审查
  → 隔离实现 + 零 DB 单测（Rust FA / 特征工程 / 卖腿）
  → 滚动训练窗（默认最近 6 个 48h 窗≈12 天）→ 标签重建（如需要）→ 特征重选 → XGBoost c50/c200 训练/测试/阈值扫
  → 182 引擎 A/B（滚动新窗严格 forward OOS + old4/fwd 对照，税后，完整性 0/0/0）
  → skeptic post 审查 → accept/reject 留档 → 更新 baseline → 下一轮四类扫描（不因单候选 reject 停止）
  ↘ 卖出问题 → 卖侧迭代 → 标签与买模型联动重校准
```

## Agent Team

| agent | 角色 | 主要输出 |
|---|---|---|
| `alpha-lead` | 主动编排者/状态机/四类汇总 triage/验收决策 | `state.json`、`decisions/`、`reports/final.md` |
| `alpha-bad-buy-analyst` | ① 买错了/买到差票（事前可识别劣质特征归因） | `findings/bad-buy-*` |
| `alpha-missed-good-analyst` | ② 没买上好票/漏买（token_profiles 健康非流水盘 + 最高涨幅 + 持续增长 + age≥2–5s 可行入场；触发/模型分/门层/延迟/覆盖全链路） | `findings/missed-good-*` |
| `alpha-sold-early-analyst` | ③ 卖早了/卖飞/部分卖过早（逐腿+卖后反事实） | `findings/sold-early-*` |
| `alpha-sold-late-analyst` | ④ 卖晚了/回吐/亏损拖长（止损/断流/确认窗/卖门） | `findings/sold-late-*` |
| `alpha-factor-architect` | 现有因子盘点与因子修改/新因子规格 | `proposals/factor-*` |
| `alpha-factor-dev` | 隔离工作树实现因子 + 单测 | `impl/*` + 分支/patch |
| `alpha-ml-trainer` | 滚动训练窗/标签/特征/训练/测试/阈值评估 | `train/*` + 模型文件/sha |
| `alpha-backtest-runner` | 182 引擎 A/B + 完整性闸门 | `ab/*` |
| `alpha-sell-analyst` | 卖侧候选设计（汇总 sold-early/late、处理冲突、买卖联动） | `proposals/sell-*`、`ab/*` |
| `alpha-skeptic` | 机制/as-of/泄漏/统计/过拟合/滚动窗合规强制闸门 | `reviews/*` |

## 使用

```
/alpha-loop:improve [--run-id <id>] [--resume] [--request <Boss需求>] [--scope all|single] [--case <win>:<token>] [--max-iterations N]
```

- 触发短语：「交易策略算法改进」「Alpha Loop」「持续改进买卖策略」「Bad Case 因子迭代」「因子研究与重训回测闭环」。
- `runDir = alpha-loop-runs/<runId>/`；详见 `references/workflow.md`（阶段、命令、验收标准、铁律）与 `config.default.json`（当前 baseline、182 路径、脚本）。
- 当前 baseline（2027-01-02 用户裁定上 r1）：`c50_base_sellv2_r1_h1_feataug`（96 特征 c50，q0.95 阈值 `4.212184429168701`）+ 策略包 `a1f05162…`（`trading-ml-sellv2-r1h1-c50-q95-rsi1-20270102`）；虚拟 `d2113204…`；旧基线 `4bd55902` / `c50_base_sellv2_oldtop80` 留档作对照。
- 权限：研究/训练/回测候选自主推进；改 main/部署/切换虚拟/删数据/实盘需 Boss 批准；**绝不自启实盘/绝不删有数据实验行**。
- 对比方法论（2027-01-02 用户修正）：候选与 baseline 必须**同基线票数/同召回对齐**后再比较主指标；禁止用不同票数的原始 q 分位结果直接下结论；报告须同时给对齐指标、原始 q 指标+票数、重叠分解（交集/仅候选/仅基线）。
- 训练窗滑动（2027-01-02 用户裁定）：默认最近 **6 个 48h 窗（≈12 天，≥50k processed tokens）** 滚动；窗口长度 L∈{4,6,8} 用 rolling-origin walk-forward 比较后预注册，禁止测试窗后挑 L。
- **迭代 vs 上线模型（2027-01-02 用户补充裁定）**：迭代/候选评估可以预留最近完整 48h 窗作严格 forward OOS（训练不含该窗）；但**最终上线/晋级模型必须包含最近数据**——候选通过后按同一 L=6 滚动协议把窗口右端移到最新完整窗重训（纳入刚评估的最近窗及之后新窗、最老窗滑出；不改已通过的特征/超参/结构，按同一 OOF 规则重算并冻结阈值）；记录 candidate/final 两套 sha/阈值/windowSet；未含最近数据的模型不得上路；最终模型不得把最近窗再冒充独立 OOS（看候选 OOS + 回归 + 上线后虚拟/实盘监控）；每个新窗/每周滚动刷新。
