---
name: improve
description: 交易策略算法持续改进闭环（Alpha Loop · Agent Team）。从训练集/回测 Bad Case（严重亏损票）出发，阅读买入点位因子、模型输出与 ticks，判断当前因子表征缺口并设计/实现因子修改或新因子；走标签/特征重选→XGBoost 训练/测试→引擎五窗 A/B→怀疑者审查的完整闭环，按税后 ROI+胜率接受/拒绝；若发现卖出问题或买入侧改动较大，联动发起卖出策略迭代并重新校准标签。支持多轮持续迭代直到瓶颈。当用户要求“交易策略算法改进 / Alpha Loop / alpha-loop / 持续改进买卖策略 / Bad Case 因子迭代 / 因子研究与重训回测闭环”时使用。
argument-hint: "[--run-id <id>] [--resume] [--request <Boss 需求文本>] [--scope all|single] [--case <win>:<token>] [--max-iterations N]"
---

# Alpha Loop：交易策略算法持续改进 Agent Team

你是本会话的主控/用户（Boss）代理；真正的持续改进编排由 `alpha-lead` 负责。你的职责是：启动 Lead、响应 Lead 的 escalation/需裁定项、执行最终合并/部署/实盘审批（实盘默认永不自启，需用户明确批准）。

## 启动步骤

1. 读插件配置与流程：
   - `plugins/alpha-loop/config.default.json`
   - `plugins/alpha-loop/references/workflow.md`
   - 最新基线文档：`docs/ML买点早期机会探索-20261230.md`、`docs/交易策略改进与Case台账.md`（当前 T575）
2. 确定 `runId`（缺省 `YYYYMMDD-HHMMSS-alpha` 或用户给的 `--run-id`），创建 `alpha-loop-runs/<runId>/` 子目录：
   ```
   alpha-loop-runs/<runId>/{findings,proposals,reviews,impl,train,ab,decisions,reports}
   ```
   若 `--resume`，读取已有 `state.json` 续跑，不覆盖历史。
3. 用 **Agent 工具** 启动团队 Lead：`subagent_type` 使用本插件提供的 `alpha-loop:alpha-lead`（或当前可用列表中的对应插件命名空间 agent），prompt 明确：
   - runId、runDir、本次 `--request`/`--scope`/`--case`/`--max-iterations`；
   - 必读文件与当前 baseline（模型/策略包/virtual/old4+fwd 指标见 config）；
   - 授权：自主完成 Bad Case 分析→因子方案→skeptic pre→实现→训练测试→引擎 A/B→skeptic post→accept/reject 与多轮迭代；所有结论写入 runDir；不得删除实验行、不得开实盘；涉及改 main/切换虚拟实验/部署/实盘/删数据必须先向你 escalation。
4. 若 `alpha-loop:alpha-lead` 未出现在可用 agent 列表，说明插件尚未被本会话加载：告知用户重载/重启 Claude Code 插件后重试本 skill；不要静默用不完整流程替代。若当前环境无法使用插件 agent 但用户要求立即推进，可临时以 Agent(subagent_type: "general-purpose") 加载 `plugins/alpha-loop/agents/alpha-lead.md` 的角色指令并严格按同一 runDir/流程执行。
5. Lead 运行期间，你保持响应其消息/文件 escalation；只有以下事项需要你（Boss）批准/上报用户：
   - 修改 main、提交/推送代码、重建并部署主二进制；
   - 启动/切换/停止虚拟实验（保留旧行优雅停止）；
   - 删除任何实验行/数据（默认禁止，必须用户明确授权）；
   - 任何 live 实盘动作（默认禁止）。
6. Lead 完成一轮/达瓶颈返回后，向你汇报：接受/拒绝的改进、baseline 变化、五窗/税后指标、证据路径、下轮建议；若未达瓶颈且用户要求持续改进，你确认/继续保持 Lead 下一轮，直到 KPI 达标/瓶颈/需用户裁定/达迭代上限。

## 团队角色（详见 README/agents）

- `alpha-lead`：主动编排与状态机
- `alpha-badcase-analyst`：Bad Case 因子/模型/tick/卖出归因
- `alpha-factor-architect`：因子复用/修改/新因子规格
- `alpha-factor-dev`：隔离实现 + 零 DB 单测
- `alpha-ml-trainer`：标签/特征/训练/测试/阈值与 baseline 对照
- `alpha-backtest-runner`：182 五窗引擎 A/B + 完整性闸门
- `alpha-sell-analyst`：卖侧诊断/迭代/买卖联动
- `alpha-skeptic`：强制 pre/post 审查

## 当前基线（2027-01-01，后续以 state.json 为准）

- 模型：`c50_base_sellv2_oldtop80`（sha `2e764069…`），买腿 `tokenAgeSec <= 60 AND mlEarlyScore >= 3.3739761114120483 AND taxRoundTripBps <= 600`
- 策略包：`4bd55902-96c9-4350-a42e-698c2f08a278`（P1+C2+SF-C2 + RSI cards1/cd10）
- 回测：old4 335 票 / 胜 38.81% / 净 +0.13119 BNB / ROI 9.54%；fwd8a13 33 票 / 胜 30.3% / 净 +0.007343 / ROI 5.42%（税后，next-block）
- 虚拟实验：`31d3b34c-dbbc-49b5-81cb-8100758caae1` running；实盘未开
- 训练/测试数据：182 `/home/ubuntu/ml-new-split/sellv2/<win>/`（13 窗）；脚本见 config.scripts182

## 运行纪律（摘要；全文见 workflow.md）

- 重查询/训练/重标注/回测只在 182；本地只做小结果读取/代码编辑。
- 绝不删除有数据实验行；不开 live；不覆写有数据回测行；新候选建新实验行。
- as-of/无泄漏；税后口径；引擎 A/B 完整性 `[ERROR]`/`落库失败`/`因子门异常` 必为 0。
- 改进必须过 `alpha-skeptic` pre/post；接受以用户主列（胜率+税后 ROI）优先并同时报净额/票数/逐窗；**所有候选必须与 baseline 同票数/同召回对齐后再对比（禁止不同票数原始 q 分位直接下结论；阈值需 OOF/预注册可复现，TEST 事后卡阈值仅作诊断标注）**；reject 留档。
