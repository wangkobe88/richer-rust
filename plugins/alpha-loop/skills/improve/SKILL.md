---
name: improve
description: 交易策略算法持续改进闭环（Alpha Loop · Agent Team 2.0）。每轮并行扫描四类问题（买错差票/没买上好票/卖早了/卖晚了），逐案或全量归因；走滚动训练窗（默认最近 12 天 48h 窗）→标签/特征重选→XGBoost 训练/测试→引擎 A/B→怀疑者审查闭环，按税后 ROI+胜率+同票数对齐接受/拒绝；卖出问题联动卖侧迭代；单个候选 reject 不停止，持续多轮迭代到瓶颈。当用户要求“交易策略算法改进 / Alpha Loop / alpha-loop / 持续改进买卖策略 / Bad Case 因子迭代 / 四类问题分析 / 因子研究与重训回测闭环”时使用。
argument-hint: "[--run-id <id>] [--resume] [--request <Boss 需求文本>] [--scope all|single] [--case <win>:<token>] [--max-iterations N]"
---

# Alpha Loop：交易策略算法持续改进 Agent Team

你是本会话的主控/用户（Boss）代理；真正的持续改进编排由 `alpha-lead` 负责。你的职责是：启动 Lead、响应 Lead 的 escalation/需裁定项、执行最终合并/部署/实盘审批（实盘默认永不自启，需用户明确批准）。

## 启动步骤

1. 读插件配置与流程：
   - `plugins/alpha-loop/config.default.json`
   - `plugins/alpha-loop/references/workflow.md`
   - 最新基线文档：`docs/ML买点早期机会探索-20261230.md`、`docs/交易策略改进与Case台账.md`（当前 T583）
2. 确定 `runId`（缺省 `YYYYMMDD-HHMMSS-alpha` 或用户给的 `--run-id`），创建 `alpha-loop-runs/<runId>/` 子目录：
   ```
   alpha-loop-runs/<runId>/{findings,proposals,reviews,impl,train,ab,decisions,reports}
   ```
   若 `--resume`，读取已有 `state.json` 续跑，不覆盖历史。
3. 用 **Agent 工具** 启动团队 Lead：`subagent_type` 使用本插件提供的 `alpha-loop:alpha-lead`（或当前可用列表中的对应插件命名空间 agent），prompt 明确：
   - runId、runDir、本次 `--request`/`--scope`/`--case`/`--max-iterations`；
   - 必读文件与当前 baseline（模型/策略包/virtual/old4+fwd 指标见 config）；
   - 授权：自主完成四类 Case 分析（bad_buy/missed_good/sold_early/sold_late）→因子/卖侧方案→skeptic pre→实现→滚动窗训练测试→引擎 A/B→skeptic post→accept/reject 与多轮迭代；所有结论写入 runDir；不得删除实验行、不得开实盘；涉及改 main/切换虚拟实验/部署/实盘/删数据必须先向你 escalation。
4. 若 `alpha-loop:alpha-lead` 未出现在可用 agent 列表，说明插件尚未被本会话加载：告知用户重载/重启 Claude Code 插件后重试本 skill；不要静默用不完整流程替代。若当前环境无法使用插件 agent 但用户要求立即推进，可临时以 Agent(subagent_type: "general-purpose") 加载 `plugins/alpha-loop/agents/alpha-lead.md` 的角色指令并严格按同一 runDir/流程执行。
5. Lead 运行期间，你保持响应其消息/文件 escalation；只有以下事项需要你（Boss）批准/上报用户：
   - 修改 main、提交/推送代码、重建并部署主二进制；
   - 启动/切换/停止虚拟实验（保留旧行优雅停止）；
   - 删除任何实验行/数据（默认禁止，必须用户明确授权）；
   - 任何 live 实盘动作（默认禁止）。
6. Lead 完成一轮/达瓶颈返回后，向你汇报：接受/拒绝的改进、baseline 变化、五窗/税后指标、证据路径、下轮建议；若未达瓶颈且用户要求持续改进，你确认/继续保持 Lead 下一轮，直到 KPI 达标/瓶颈/需用户裁定/达迭代上限。

## 团队角色（详见 README/agents）

- `alpha-lead`：主动编排、四类汇总 triage 与状态机
- `alpha-bad-buy-analyst`：买错了/买到差票 Case 分析
- `alpha-missed-good-analyst`：没买上好票/漏买 Case 分析
- `alpha-sold-early-analyst`：卖早了/卖飞 Case 分析
- `alpha-sold-late-analyst`：卖晚了/回吐 Case 分析
- `alpha-factor-architect`：因子复用/修改/新因子规格（消费买侧 findings）
- `alpha-factor-dev`：隔离实现 + 零 DB 单测
- `alpha-ml-trainer`：滚动训练窗/标签/特征/训练/测试/阈值与 baseline 对照
- `alpha-backtest-runner`：182 引擎 A/B（滚动新窗 + old4/fwd）+ 完整性闸门
- `alpha-sell-analyst`：卖侧候选设计（消费 sold-early/late、处理冲突、买卖联动）
- `alpha-skeptic`：强制 pre/post 审查（含滚动窗合规）

## 当前基线（2027-01-02 用户裁定上 r1，后续以 state.json 为准）

- 模型：`c50_base_sellv2_r1_h1_feataug`（sha `da2a774b…1cca466`，96 特征 c50），买腿 `tokenAgeSec <= 60 AND mlEarlyScore >= 4.212184429168701 AND taxRoundTripBps <= 600`
- 策略包：`a1f05162-3d3d-4c24-94fa-ce9e3478bb12`（`trading-ml-sellv2-r1h1-c50-q95-rsi1-20270102`；卖 10 腿同旧基线 `4bd55902`）
- 虚拟实验：`d2113204-50e4-4bdd-989f-e336c5c95e4d`（`virtual-ml-early-r1h1-c50q95-rsi1-20270102`，running；旧虚拟已停止保留行）；实盘未开
- 历史对照：旧基线 `4bd55902`/`c50_base_sellv2_oldtop80` 留档；r1 31d3 同窗诊断回测 `115b39dc` 28票/胜39.29%/+0.002775 BNB/ROI 2.40% vs 旧基线 21票/28.57%/+0.000279/0.32%
- 训练/测试数据：182 `/home/ubuntu/ml-new-split/sellv2/<win>/`（历史 13 窗）+ 滚动训练窗协议（默认最近 6 个 48h 窗≈12 天；L∈{4,6,8} 用 rolling-origin walk-forward 预注册选择；滑出旧窗仅历史退窗诊断，非独立 OOS）；**迭代/候选模型可预留最近完整窗作严格 forward OOS，但上线/晋级最终模型必须把窗口右端移到最新完整窗重训、纳入最近数据**（沿用已通过特征/超参/结构，按同一 OOF 规则重算冻结阈值；记录 candidate/final 两套 sha/阈值/windowSet；未含最近数据的模型不得上线；最终模型不把最近窗再当独立 OOS）；脚本见 config.scripts182

## 运行纪律（摘要；全文见 workflow.md）

- 重查询/训练/重标注/回测只在 182；本地只做小结果读取/代码编辑。
- 绝不删除有数据实验行；不开 live；不覆写有数据回测行；新候选建新实验行。
- as-of/无泄漏；税后口径；引擎 A/B 完整性 `[ERROR]`/`落库失败`/`因子门异常` 必为 0。
- 改进必须过 `alpha-skeptic` pre/post；接受以用户主列（胜率+税后 ROI）优先并同时报净额/票数/逐窗；**所有候选必须与 baseline 同票数/同召回对齐后再对比（禁止不同票数原始 q 分位直接下结论；阈值需 OOF/预注册可复现，TEST 事后卡阈值仅作诊断标注）**；reject 留档。
- **每轮四类问题并行扫描**（bad_buy/missed_good/sold_early/sold_late），单个候选 reject 或某类改善不停止；**训练窗按滚动协议往近窗滑动**（默认 6 个 48h 窗≈12 天；迭代可留最近窗做严格 forward OOS；上线最终模型必须包含最近数据重训；滑出旧窗仅历史退窗验证）。
