# Alpha Loop 工作流与运行手册

本文件是 `alpha-loop` Agent Team 的唯一流程真相源；所有 Agent 开始工作前必须先读本文件和 `config.default.json`。
默认工作目录：仓库根（本地）与本机既有的 182 远程执行方式。**重查询/重回测/训练/重标注一律在 182 执行；本地只做小结果读取和代码/文档编辑。**

## 0. 运行目录与状态

每轮 run 在 `alpha-loop-runs/<runId>/` 下落地（重活产物可在 182 的 `/home/ubuntu/ml-new-split/alpha-loop/<runId>/` 镜像）：

```
alpha-loop-runs/<runId>/
  state.json                 # Lead 维护：阶段、baseline、候选、结论、下一步
  findings/
    bad-buy-<id>.json/.md       # 买错了/买到差票
    missed-good-<id>.json/.md   # 没买上好票/漏买
    sold-early-<id>.json/.md    # 卖早了/卖飞
    sold-late-<id>.json/.md     # 卖晚了/回吐
  proposals/
    factor-<id>.json/.md     # 因子方案/规格
    sell-<id>.json/.md       # 卖出策略方案
  reviews/
    <target>.json/.md        # 怀疑者 pre/post 裁决
  impl/
    <id>.json                # 实现记录（分支/commit/文件/测试）
  train/
    <id>.json                # 标签/特征/训练/测试结果
  ab/
    <id>.json                # 引擎 A/B 结果
  decisions/
    <id>.json/.md            # accept / reject / revise 及证据
  reports/
    final.md                 # 本轮总结（含接受/拒绝、baseline 变化、遗留瓶颈）
```

- Lead 是 `state.json` 唯一写者；其他 Agent 只写自己负责的子目录。
- 所有结论必须带可复现证据路径、样本量、窗口明细；**reject 也必须留档**，不能覆盖旧记录。
- 持续多轮：一轮结束（accept 或 reject 收口）后，Lead 读取最新 baseline 和 KPI，若未达瓶颈且未到 `maxIterationsPerRun`，自动新建 round/候选继续；只有达到瓶颈、需要 Boss 裁定（上线/实盘/删实验等）或达到上限才停止并汇报。

## 1. 角色与交接

| Agent | 职责 | 输入 | 输出 |
|---|---|---|---|
| `alpha-lead` | 主动编排、状态机、分派、四类问题汇总 triage、验收、归档、升级 Boss | Boss 需求、state、各 Agent 报告 | `state.json`、`reports/final.md`、决策记录 |
| `alpha-bad-buy-analyst` | **四类之一（买错了/差票）**：已买入劣质票的事前可识别特征/因子/模型/门层缺口；区分卖晚/卖早/不可避成本 | 数据路径、baseline、问题约束 | `findings/bad-buy-*` |
| `alpha-missed-good-analyst` | **四类之一（没买上好票）**：形态健康且大涨的好票为何没买/少赚；覆盖/触发/模型分/门层/去抖/执行全链路 | 好票定义、窗口、baseline | `findings/missed-good-*` |
| `alpha-sold-early-analyst` | **四类之一（卖早了）**：卖后继续上涨/部分卖过早/错失右尾；逐腿与卖后路径反事实 | 退出记录、ticks、卖侧定义 | `findings/sold-early-*` |
| `alpha-sold-late-analyst` | **四类之一（卖晚了）**：回吐/亏损拖长/止损与确认窗慢/卖门阻拦；逐腿归因 | 退出记录、ticks、卖侧定义 | `findings/sold-late-*` |
| `alpha-factor-architect` | 基于买侧 findings（bad-buy/missed-good）提出因子修改/新因子方案；先查现有 FA 因子复用/组合 | 买侧 findings、代码、因子清单 | `proposals/factor-*` |
| `alpha-factor-dev` | 在隔离工作树实现因子/特征工程代码与零 DB 单测；返回 patch/commit；不改 main、不操作实盘 | 通过 pre 审查的 factor 规格 | `impl/*`、代码分支/补丁、测试结果 |
| `alpha-ml-trainer` | 按滚动训练窗协议重建标签/数据集（如需要）、特征重选、训练/测试/阈值评估、窗口长度敏感性；比较 baseline | accepted 因子/标签变化、rollingWindowPolicy | `train/*`、新模型文件与指标 |
| `alpha-backtest-runner` | 182 上跑引擎 A/B（滚动新窗 + old4/fwd 对照）、完整性闸门、统计汇总；不删实验、不复用有数据行强跑 | 候选策略包/模型/卖侧变体 | `ab/*` |
| `alpha-sell-analyst` | **卖侧候选设计**：消费 sold-early/sold-late findings，处理早卖/晚卖冲突，产出单变量卖腿/卖门/cards/cooldown 候选；买卖联动 | sold-early/sold-late findings、新买侧结果、baseline 卖腿 | `proposals/sell-*`、`ab/*` |
| `alpha-skeptic` | 强制审查：机制/前视/标签泄漏/口径/样本/多重检验/过拟合/滚动窗合规；pre 与 post 两级裁决 | 任何候选/结果 | `reviews/*`（approve/revise/reject） |

原生 `SendMessage`/`ListAgents` 可用时优先直接交互；同时所有结论落文件，防止上下文丢失。无法直接通信时由 Lead 顺序派发并在 `state.json` 记进度。

## 2. 标准迭代流程（Lead 驱动）

### Phase 0：确认 baseline（每轮开始）

1. 读 `state.json`（若 resume）与 `config.default.json` 的 `baseline`，核对当前 virtual 实验、模型 sha、策略包 id、old4/fwd 指标。
2. 任何 182 重活前执行闸门：
   - 工作树 `git rev-parse --short HEAD` 等于预期提交且已跟踪文件干净（有未预期改动先停下报告）；
   - 在树内打印相关版本（注册表版本/策略包版本/模型 sha/二进制 mtime/源码是否含目标提交）；
   - 记录到 `state.json.baselineCheck`。
3. 若用户提供新需求或新 baseline，更新 state 后开始。

### Phase 1：四类问题 Case 观察与归因（并行，强制全覆盖）

**每一轮 Phase 1 必须并行派发四个 Case-class Agent（不再只扫损失票）**；每个 Agent 独立输出自己的 findings 文件，Lead 汇总去重并处理跨类冲突/交接。四类问题定义：

1. **`bad_buy` — 买错了/买到差票**（`alpha-bad-buy-analyst`）：
   - 已买入票中买点时刻就存在可事前识别劣质性质、后续走坏导致亏损（非卖晚/非卖早/非不可避成本）；
   - 必须还原 fire tick 的 `mlEarlyScore`/阈值/排名、FA 因子与门层；给同窗赢家对照与事前可算的因子/模型/门/阈值缺口。
2. **`missed_good` — 没买上好票/漏买**（`alpha-missed-good-analyst`）：
   - **好票口径（2027-01-02 用户修订，强制）**：① `token_profiles` 形态健康（`category ∉ {wash, high_mcap_wash, pump_dump}`，排除流水盘/拉高出货系列；缺 profile 须先跑 `richer-cli build-token-profiles --experiment <id>|--days <N>`）；② **最高涨幅较大**（峰值价相对首价 / `max_change_percent`，不是最终涨幅；报告阈值敏感性）；③ **增长较持续**（不是上去后一下子跌下来的尖峰：峰后回撤可控、峰值段可跨多块/数十秒维持）；④ **可行入场时点**（早期 <2s 买不进去/差价大的机会不算好机会；以 age≥2-5s 后仍可捕获的涨幅为准，并单列早期尖峰剔除量）。好票定义只做选案标签，不做交易规则；
   - 票本身形态健康且涨幅显著，但策略未买入或明显少赚；
   - 全链路定位：是否进 universe/preFilter、买腿条件是否触发、模型分是否达阈值、门层/税率/信号冷却是否拦、去抖/确认/执行是否漏单；
   - 区分 `strict_missed`（零买入）与 `under_captured`（买晚/卖飞转 sold-early）。
3. **`sold_early` — 卖早了/卖飞/部分卖过早**（`alpha-sold-early-analyst`）：
   - 卖出后价格继续显著上涨/更高峰值；区分全清早卖、部分卖卡过早、止盈/止损/RSI/断流/famousSellTopExit 等逐腿原因；
   - 必须给卖后路径反事实与「事前可判据下延迟卖出是否仍安全」的风控分析；合理风控不得误判为卖早。
4. **`sold_late` — 卖晚了/回吐/亏损拖长**（`alpha-sold-late-analyst`）：
   - 持仓峰值利润回吐、亏损扩大、硬止损/断流/下跌止损/确认窗/冷却/卖门/优先级导致离场过晚；
   - 与 `bad_buy` 明确切分（买点即差且无可保本窗口→转 bad_buy）；给逐腿未触发/被拦/确认窗慢的证据。

**数据来源（按问题需要组合）**：
- `/home/ubuntu/ml-new-split/sellv2/<win>/rows.jsonl.gz + features.f32.gz + meta.json`（13 窗训练/测试集的标签、早期帧、真实 FA 特征；新滚动窗按 rolling policy 生成）；
- 回测/虚拟实验的 `trades`、`strategy_signals`（DB 只读；182 上用 service key；本地不得做全表聚合）；
- tick cache `/home/ubuntu/richer-ml-engine/data/tick-cache/backtest/<win>/`、`wss_events`/`wss_price_ticks`（小窗/单票可读，重活 182）；
- baseline 回测日志/交易明细（`/home/ubuntu/ml-new-split/ab_logs/...`、DB 按 experiment_id）。

**每个 Case 必须回答**：
1. fire tick 时刻的模型输出 `mlEarlyScore`、排名/阈值、因子快照与门层结论；
2. 哪些现有键能/不能区分该 Case 与同窗对照/赢家；读数是否缺失异常；
3. 路径与退出腿是买点选错、卖早了、卖晚了还是费用/滑点/流动性不可避成本；
4. 若是因子/模型/门层/卖侧缺口：给出机制、样本量、窗口、as-of 证据与预期改进方向；
5. Lead 汇总：四类各自 case 数/潜在净额/共性排序、跨类冲突（如放宽漏买 vs 拦坏票；延迟卖 vs 回吐保护）、需交接项（sold-early/late→sell-analyst；bad-buy/missed-good→factor-architect/trainer；卖出线索→sell-analyst）。

**纪律**：禁止把事后观察到的最优路径当规则；区分「事后更优」与「事前可算」；统计必须报告窗口/票数/正负分布，避免单票叙事；四类报告每轮必须齐全（可写「该类本轮无显著案例」但必须给扫描口径与零结果证据）。

### Phase 2：因子方案与预审

- `alpha-factor-architect` 先盘点现有 FA 因子全集（Rust `getFactorKeys`/`factor_map.rs`/`keys.rs`/`types.rs` 与当前 top80），优先复用/组合/修正现有键；只有语义无法表达才新增键。
- 规格必须含：
  - 名称、语义、精确公式/状态更新点、**as-of 口径**（now 必须由调用方传入，禁止 Date.now/未来数据）；
  - 缺失/空值语义与 fail-open/fail-closed 方向；数据依赖与是否可重放/乱序收敛；
  - 预期在哪些 Bad Case 上产生分离、预期方向/阈值区间、与现有因子的共线性；
  - 复杂度/内存/热路径风险（FA 因子表字面量禁止对象展开；先算 const 再写普通键）；白名单/注册表/单测清单；
  - 验证路径：仅买侧特征选模？还是同时进策略条件/卖腿；
  - 是否改动标签口径（一般不改；只改特征/模型侧）。
- `alpha-skeptic` pre 审查：机制是否成立、是否前视/泄漏、样本是否足够、是否重复已有因子、是否有更简单替代、是否值得进训练。裁决 `approve|revise|reject`；Lead 只在 approve 后派实现/训练。

### Phase 3：实现与测试（因子/特征）

- 在隔离 worktree 或独立分支实现（不直接改 main、不动正在跑的虚拟实验代码路径）；实现后：
  - 新增/改写因子必须有零 DB 零网络单测（公式精确值、as-of/乱序/缺口/空值反证、旧键不改义）；
  - 更新相关键白名单/注册表/文档；
  - 跑对应 crate 单测 + 必要构建；
  - 记录 `impl/<id>.json`：branch/commit、文件列表、测试命令与结果、是否需重建二进制/部署。
- 若因子只是特征工程（已有键组合/特征选择/模型超参），不需要 Rust 代码改动时，由 `alpha-ml-trainer` 直接按新特征清单实验并留档。

### Phase 4：标签、特征选择、模型训练/测试

#### Phase 4A：滚动训练窗与测试集协议（2027-01-02 用户裁定，强制）

- **背景**：固定 train9（~19 天）离近窗越来越远，近窗效果衰减；训练窗需随新数据向前滑动，最老窗滑出。
- **窗口单位**：统一 48h 窗口（延续现有 `sellv2` 窗口边界，尽量 UTC 整点/对齐现有 T0 等）；窗口内所有样本带明确起止时间。
- **默认训练窗长**：**L = 6 个连续 48h 窗（约 12 天）**，且要求 ≥ `minTrainProcessedTokens=50000`（processed tokens；见 `config.rollingWindowPolicy`）；若不足则向前多取窗并记录；若过多（>8 窗）不自动膨胀，除非 walk-forward 证明需要。
- **滑动节奏**：每完成一个新的 48h 窗，追加到训练集尾部并滑出最老窗（步长 1 窗；若计算资源紧张可按周=3 窗批量重训，但窗口长度/顺序不变）。
- **测试集口径（两层）**：
  1. **严格 forward OOS（主评估）**：训练截点之后的最新完整窗（训练中从未出现的未来窗），不参与任何特征选择/阈值/模型选择/策略包调参；每次评估前冻结特征、模型、阈值、策略包。
  2. **滑出旧窗（历史退窗验证）**：刚滑出训练集的旧窗可作为诊断/区间验证，但因历史上参与过特征/模型选择，必须标注 `selection_history_exposed`，**不得称独立 OOS**；用于观察窗口长度/漂移，不用于最终接收依据。
- **窗口长度 L 的方案选择**：不能拍脑袋或看测试窗挑 L。用 **rolling-origin walk-forward** 在已有历史上比较 L∈{4,6,8} 窗（约 8/12/16 天）：
  - 对每个可用测试窗 w，用其之前紧邻 L 窗训练（严格过去）、窗内 OOF 选阈值/特征、在 w 上记同票数指标（胜率/税后 ROI/均值/中位/净额/逐窗方向）；
  - 预注册选择规则（如最小化跨窗胜率/ROI 方差与均值加权，且每窗样本量足够）后冻结 L，不能反复试 L 直到某窗最好；
  - 当前推荐初值 L=6（~12 天，~6 万 processed tokens），L=4 偏短（~4.8 万）仅作备选，L=8 偏旧但可作对照；待新滚动窗积累后复核。
- **迭代模型 vs 上线最终模型（2027-01-02 用户裁定，强制区分）**：
  - **迭代/候选评估模型**：可以（且应）预留最近 1 个完整 48h 窗作为严格 forward OOS，训练集截止到该 holdout 窗之前；特征/阈值/模型/策略包均不得用 holdout 窗调参。其 forward OOS 指标用于 accept/reject 决策。
  - **上线/晋级最终模型（最后一步强制）**：候选通过并决定上线后，**必须立即用包含最近数据的目标重训最终部署模型**——沿用同一滚动长度 L（默认 6 个 48h 窗）与已通过评估的特征集/超参/结构，但窗口右端移动到**最新完整窗**（把刚作为 forward OOS 的最近窗及此后新完成的窗纳入训练，最老窗相应滑出）；不得因为最终模型训练集变了就重新做特征/结构搜索或看测试结果调参；阈值按同一预注册 OOF 规则在最终训练窗上计算并冻结（记录 candidate threshold 与 final threshold）。**任何缺最近数据、窗口右端停在旧窗的评测版模型不得直接作为上线模型**；最终模型记录 `finalWindowSet`、模型 sha256、训练/评估口径。
  - **最终模型的验证口径**：上线前严格 forward OOS 指标属于候选模型（不含最近窗）；最终模型因按定义包含最近窗，不得把该窗再冒充独立 OOS；保留候选 OOS 报告 + 最终模型在 old4/fwd 与既有滚动窗上的回归对照 + 上线后虚拟/实盘前向监控（最终效果以线上为准）。
  - **滚动刷新**：每个新完成 48h 窗（或每 3 窗=周批量）按同一规则滚动重训最终模型并重选阈值，保留旧版本 sha/可回滚；切换虚拟/实盘仍按权限边界（需 Boss 批准，绝不自启实盘）。
- **Purge/边界**：训练/测试窗之间至少 1h purge，或剔除跨边界 token/标签未在边界前结算的 token；继承现有去重/无前视审计。
- **数据集构建**：新窗用与 baseline 一致的 sell legs/执行模型/税过滤/params（`build_sellv2_datasets.cjs` 中的 PACK_ID/ML_MODEL/窗口表要按当前 baseline 更新；新窗实验行 clone 自当前 baseline，保留旧行、不覆盖有数据行；`BACKTEST_TICK_CACHE_FROZEN=1`）；每个 `train/*.json` 记录 `windowSet:{candidateTrain,strictForward,historicalSlidOut,old4,finalModelTrain}` 与每窗时间/行数/token 数、candidate/final 模型 sha 与阈值。
- **当前过渡**：现有 `sellv2` 最新窗为 T0（止于 2026-12-31T08:00Z）；先按 48h 边界补齐 2026-12-31T08:00Z 之后的新窗数据，再执行第一次滚动重训；历史 `old4` + `fwd8a13` 继续作回归对照，但新决策主对照逐渐转向滚动新窗。

#### Phase 4B：原有标签/训练流程

- 若卖出策略/执行价/标签口径变化，先重建标签（182，`richer-cli ml-dataset`；需 `BACKTEST_TICK_CACHE_FROZEN=1`；旧 13 窗保持可复现，新窗进入滚动集合；注意 `config.executionModel.enabled/delayBlocks`、`taxFilter.maxRoundTripBps=600`、`positionManagement.perCardBNB=0.001`；新窗口 clone 自基线并保留旧实验行）。
- 若只改买入特征/因子：特征矩阵需重新生成（如新因子加入后 ml-dataset 新数据集特征列包含该键），再特征重选 + 训练。
- 训练/测试协议以当前 `scripts_tax/ml_early_tax_sweep.py` 为准：
  - train 9 窗、test old4 4 窗、`--gross-labels --no-tax-features --exclude-train-tax-above-bps 600 --test-tax-above-bps 600`（如新方案有税率特征需单独说明）；
  - 4 折 token 分组 seed42 OOF，报告 c50/c200 及 q 阈值（至少 q0.95/q0.96/q0.97/q0.98）的 TEST 票数/均值/中位/胜率/逐窗、OOF；
  - 对照必须包含 baseline 模型同测试集指标；特征重选需与 baseline top80 对照，不稳定或更差则拒绝；
  - 产出模型 JSON + sha256 + 精确阈值 + 元信息（name/version）；记录 `train/<id>.json`。
- **验证窗口术语（强制，2027-01-02 用户修正）**：只有**不在模型训练集（train9）且不在候选选择/调参集**的窗口才可称「独立 OOS/独立 forward 验证」（如 w450 真 forward，但 64票/3触发仅低功效方向参考）；仅不在 old4、但属于 train9（g05/g06/g13-trunc/T0 等）的窗口只能称「非 old4/train 窗配对验证」，必须披露买模型 in-sample 风险，不能称为独立 OOS。卖侧规则在 train 窗上做同买入集双臂配对可作内部有效性验证，但外推结论需真 forward。
- **同召回/同基线票数对比（强制方法论，2027-01-02 用户修正）**：
  - 任何候选模型与 baseline 对比时，必须做**同召回对齐**：按预注册规则选择候选阈值，使候选选中票数（tokens）与 baseline 在同一评估集对齐（OOF 端对齐 baseline OOF 票数；TEST/引擎端对齐 baseline 同票数），再比较 mean/median/胜率/净额/ROI/逐窗；禁止直接用两个不同票数的原始 q 分位结果（如候选 464 票 vs baseline 335 票）下「变好/变差」结论，也不得只报原始 q0.95。
  - 阈值选择不得在 TEST 上事后挑选后当可部署阈值：正式 accept 需 OOF/训练集选阈值或预注册同票数对齐规则；诊断性 TEST 同票数结果必须标注 `post-hoc test calibration`。
  - 报告必须同时给出：①同票数对齐后的指标（含逐窗票数与方向）；②原始 q 分位指标及票数供参考；③重叠分解（交集/仅候选/仅基线票数、mean/胜率/sum），解释增益来自换票还是排序质量。
  - 引擎 A/B 若候选与 baseline 买入票数不同，同样必须通过阈值对齐到同票数（或按预注册同票数口径）后再作主对比，ROI/净额/胜率同报。
- 禁止用测试集调参后只报最优；Lead 记录所有尝试（含拒绝）避免多重检验漂移。

### Phase 5：引擎 A/B

- 用 `alpha-backtest-runner` 在 182 上对新模型/策略包/卖腿变体跑 **滚动协议新窗（严格 forward OOS，主评估）+ old4 4 窗/fwd8a13（历史回归对照）**（必要时追加未见窗口）：
  - 克隆新实验行（保留所有旧行，**绝不删除有数据实验行**；不要对已有数据实验强跑污染）；
  - config 固定：`strategyId=<候选包>`、`mlModel={name,path,sha256,version}`、`executionModel={enabled:true,delayBlocks:1,buyImpactBps:0,sellImpactBps:0}`（如做冲击测试单独标明）、`taxFilter={maxRoundTripBps:600}`、`positionManagement={perCardBNB:0.001}`；
  - 回测完整性：日志 `[ERROR]` / `落库失败` / `因子门异常` 均必须为 0；
  - 报告每窗 token 数/胜率/净额/ROI/花费 + 滚动新窗逐窗 + old4 汇总 + fwd8a13；如有可能给出逐票变化（改善/恶化数量、最大贡献/拖累）；
  - 与 baseline 同窗同口径对比；记录 `ab/<id>.json`。
- 接受/拒绝候选（Lead + skeptic post）：
  - 主列：胜率 + 税后 ROI（用户口径）；同时看净额/交易频次；
  - **必须同基线票数/同召回对比**：候选若改变阈值/特征/目标导致票数变化，先按预注册同票数规则对齐到 baseline 票数再比较主列；不同票数的原始对比只能作为诊断附注；
  - old4 4 窗应多数/全部同向为正；fwd8a13 窗口短、样本少，小幅波动需解释但不忽略明显回归；
  - 无泄漏、无单票/单窗主导、无不可解释机制，才可 accept；
  - **accept 后上线前最后一步**：按 Phase 4A「上线/晋级最终模型」用窗口右端=最新完整窗重训最终模型（含最近数据，不改特征/超参，按同一 OOF 规则冻结阈值），记录 finalWindowSet/model sha/final threshold；未完成这一步不得切换虚拟/上线；
  - reject 必须留档原因；accept 后更新 state baseline；上线/切换虚拟实验/合并 main/实盘需按权限（未获用户授权不得开 live）。

### Phase 6：卖出侧迭代与买卖联动

- 触发：每轮 Phase 1 的 `sold_early`（卖早/卖飞/部分卡过早）与 `sold_late`（卖晚/回吐/止损/确认窗/卖门）findings，或买入侧大改（阈值收紧、持仓更久、新因子使入选票分布变化）后卖侧标签/卖腿需重新校准。
- `alpha-sold-early-analyst` 与 `alpha-sold-late-analyst` 先各自逐腿定位；`alpha-sell-analyst` 汇总两边发现、显式处理早卖 vs 回吐冲突（单变量候选，双侧反事实），可使用已有分析脚本与 T575 产物（`/home/ubuntu/ml-new-split/ab_logs/sell_iter/`、策略包库、`sell_iter_run_variant.cjs`）；优先策略包层改动（条件/阈值/优先级/cards/cooldown/sellDebounce/卖门 policy），其次才引擎代码（需单测）。
- 卖侧 A/B 同样五窗 + 完整性 0；接受标准同上。若卖出策略变更显著改变标签（退出价/时间），回到 Phase 4 重新生成标签并重训买模型，直到买卖联合收敛。
- 当前已知约束：`ml-dataset` 卖腿模拟按首次卖信号全清、不模拟 cards 部分卖（sellv3 与 sellv2 逐位一致）；如要把 RSI cards1 等部分卖精确纳入标签，需实现 cards 账本模拟并做旧口径回归对照。

### Phase 7：收口、归档与持续迭代

- Lead 写 `decisions/<id>.json`、`reports/final.md`、更新 `state.json`；如同步文档，更新 `docs/ML买点早期机会探索-*.md`、`docs/交易策略改进与Case台账.md`。
- 只有在：KPI 达标 / 明确瓶颈 / 需要 Boss 权限动作 / 达 maxIterations 时停止并汇报；否则自动进入下一轮。**单个候选 reject 或某类问题（如 r1 的 bad_buy）改善都不是停止理由**：下一轮重新四类并行扫描，检查新引入/暴露的 missed_good / sold_early / sold_late / 剩余 bad_buy，并继续提出候选。
- 任何结论不得修改/删除历史实验行；新虚拟实验启动前先优雅停止旧虚拟实验并保留行；实盘永不自动开启。

## 3. 铁律（所有 Agent 必读）

1. **绝不删除有数据的实验行**（级联删 `wss_price_ticks` 全局历史）；误跑只停进程置 stopped 留行，由用户决定删除。
2. **不开实盘**：未得到用户明确批准，不启动/不切换 live；当前只允许虚拟实验/回测。
3. **重活只在 182**：直连 Supabase 大表聚合、全历史 tick、训练/重标注/回测都在 182；本地只做小查询/编辑/测试。
4. **前视/泄漏零容忍**：标签/因子/特征 as-of；FA 周期判定禁 `Date.now`（now 由调用方传入）；标签 exit 不使用未来；统计反证+单测锁定。
5. **口径一致**：引擎/回测/虚拟/fwd 都扣协议费+税；`executionModel` next-block 成交价；`taxFilter` 税率过滤；对比必须同口径（税后净额/ROI/胜率）。
6. **变更可验证**：每个因子/卖腿/策略包改动必须有零 DB 单测或引擎 A/B 证据，并记录 commit/实验 id/日志路径。
7. **历史证据留档**：reject 也要写原因；baseline 变化必须更新 `state.json` 和文档台账。
8. **权限边界**：研究/分析/回测/候选实验行可自主做；修改 main/合并/部署/切换虚拟实验/实盘/删数据需 Lead 向主会话/Boss 汇报获批（除非用户明确预授权）；所有大模型/新因子实现必须在隔离 worktree/分支。
9. **报告要克制**：样本少/单票驱动/多重检验风险必须明说；不接受「看起来更好」而无逐窗/机制/反证。

## 4. 常用 182 路径与命令参考

- 182 ML 工作目录 `/home/ubuntu/ml-new-split`；当前卖侧标签数据 `sellv2/<win>/`（13 窗）。
- 训练脚本：
  ```bash
  cd /home/ubuntu/ml-new-split/scripts_tax
  python3 ml_early_tax_sweep.py \
    --tax-profiles /home/ubuntu/ml-new-split/tax_profiles_datasets.json \
    --feature-json <feature_json> \
    --train-dir /home/ubuntu/ml-new-split/sellv2/w3,... ; \
    --test-dir /home/ubuntu/ml-new-split/sellv2/g01,... ; \
    --gross-labels --no-tax-features --exclude-train-tax-above-bps 600 --test-tax-above-bps 600 \
    --folds 4 --seed 42 --nthread 4 --out-dir <models_dir> --out <res.json>
  ```
- 数据集生成（必须 frozen cache）：
  ```bash
  BACKTEST_TICK_CACHE_FROZEN=1 <binary> ml-dataset -e <clone_exp_id> --out <out_dir> \
    --slice-start <ISO> --slice-end <ISO>
  ```
- 引擎 A/B 可复用 `/home/ubuntu/ml-new-split/scripts_tax/sell_iter_run_variant.cjs --packId <id> --tag <tag> --modelName ... --modelPath ... --modelSha ... --modelVersion ... --concurrency 2`（克隆 g01~g04 + fwd8a13 新行，返回 summary）。
- 实验查询/克隆工具：`richer-cli clone-experiment`、`richer-cli backtest`（新行用 `--force`；旧有数据行禁止强跑）、DB 查询通过 182 `/home/ubuntu/richer-rust` 的 dotenv/service key。

## 5. 当前 baseline（2027-01-02 用户裁定 r1 上线；后续以 state.json/文档为准）

- 策略包：`a1f05162-3d3d-4c24-94fa-ce9e3478bb12`（`trading-ml-sellv2-r1h1-c50-q95-rsi1-20270102`，买腿阈值 4.212184429168701；卖 10 腿与基线 `4bd55902` 相同）
- 模型：`c50_base_sellv2_r1_h1_feataug`（sha `da2a774b…1cca466`，96 特征 c50），买腿 `tokenAgeSec <= 60 AND mlEarlyScore >= 4.212184429168701 AND taxRoundTripBps <= 600`
- 卖侧：P1+C2+SF-C2 组合 + RSI 三早卖腿 `cards:1 / cooldown 10s`；不限制 token type
- 历史回测对照（r1 模型，2027-01-02 跑批）：old4/fwd 见 `alpha-loop-runs`/T583 记录；31d3 同窗诊断回测 `115b39dc` 28 票 / 胜 39.29% / 净 +0.002775 BNB / ROI 2.40%（基线 old c50 `68ef4527` 21/28.57%/+0.000279/0.32%）
- 虚拟实验：`d2113204-50e4-4bdd-989f-e336c5c95e4d`（running，只虚拟，未开实盘）；旧实验均已优雅停止保留行
- 训练/测试数据：现有 `sellv2` 13 窗（历史 train9/old4 仍可复现）；新评估按 Phase 4A 滚动窗协议（默认 L=6 个 48h 窗≈12 天；迭代/候选模型可预留最近完整窗作严格 forward OOS；**上线/晋级最终模型必须用窗口右端=最新完整窗重训、把最近数据纳入训练**，滑出窗仅历史退窗诊断；最终模型与候选模型分开记录 sha/阈值）
- 文档：`docs/ML买点早期机会探索-20261230.md`、`docs/交易策略改进与Case台账.md`（最新 T583）
