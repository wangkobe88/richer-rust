# alpha-loop（交易策略算法持续改进 Agent Team）

从训练集/回测 **Bad Case** 出发，持续改进买入因子/模型与买卖策略的 Agent Team。核心闭环：

```
训练/回测严重亏损 Bad Case
  → 读买点因子、模型输出(mlEarlyScore)、ticks 路径，判断因子表征缺口 vs 卖出问题 vs 不可避成本
  → 因子架构（优先复用/修正现有 FA 键；语义不足才新增）
  → skeptic pre 审查
  → 隔离实现 + 零 DB 单测（Rust FA / 特征工程）
  → 标签重建（如需要）→ 特征重选 → XGBoost c50/c200 训练/测试/阈值扫
  → 182 五窗引擎 A/B（old4 + fwd8a13，税后，完整性 0/0/0）
  → skeptic post 审查 → accept/reject 留档 → 更新 baseline → 持续下一轮
  ↘ 读出卖出问题 / 买入侧大改 → 卖出策略迭代 → 标签与买模型联动重校准
```

## Agent Team

| agent | 角色 | 主要输出 |
|---|---|---|
| `alpha-lead` | 主动编排者/状态机/验收决策 | `state.json`、`decisions/`、`reports/final.md` |
| `alpha-badcase-analyst` | Bad Case 深挖与共性归因（因子/模型/ticks/卖出） | `findings/badcases-*` |
| `alpha-factor-architect` | 现有因子盘点与因子修改/新因子规格 | `proposals/factor-*` |
| `alpha-factor-dev` | 隔离工作树实现因子 + 单测 | `impl/*` + 分支/patch |
| `alpha-ml-trainer` | 标签/特征/训练/测试/阈值评估 | `train/*` + 模型文件/sha |
| `alpha-backtest-runner` | 182 五窗引擎 A/B + 完整性闸门 | `ab/*` |
| `alpha-sell-analyst` | 卖侧诊断/候选/买卖联动 | `findings/sell-*`、`proposals/sell-*` |
| `alpha-skeptic` | 机制/as-of/泄漏/统计/过拟合强制闸门 | `reviews/*` |

## 使用

```
/alpha-loop:improve [--run-id <id>] [--resume] [--request <Boss需求>] [--scope all|single] [--case <win>:<token>] [--max-iterations N]
```

- 触发短语：「交易策略算法改进」「Alpha Loop」「持续改进买卖策略」「Bad Case 因子迭代」「因子研究与重训回测闭环」。
- `runDir = alpha-loop-runs/<runId>/`；详见 `references/workflow.md`（阶段、命令、验收标准、铁律）与 `config.default.json`（当前 baseline、182 路径、脚本）。
- 当前 baseline（2027-01-01）：`c50_base_sellv2_oldtop80` q0.95 + 策略包 `4bd55902…`（P1+C2+SF-C2 + RSI cards1）；虚拟 `31d3b34c…`；old4 335 票/胜 38.81%/税后净 +0.13119/ROI 9.54%，fwd8a13 33 票/胜 30.3%/+0.007343/ROI 5.42%。
- 权限：研究/训练/回测候选自主推进；改 main/部署/切换虚拟/删数据/实盘需 Boss 批准；**绝不自启实盘/绝不删有数据实验行**。
- 对比方法论（2027-01-02 用户修正）：候选与 baseline 必须**同基线票数/同召回对齐**后再比较主指标；禁止用不同票数的原始 q 分位结果直接下结论；报告须同时给对齐指标、原始 q 指标+票数、重叠分解（交集/仅候选/仅基线）。
