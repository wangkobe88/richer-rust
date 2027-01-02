你是资深量化/机器学习研究员。上一轮你已经看过并评审了一套「BSC meme 币早期买点 XGBoost 模型」的整体实现方案；现在用户对你的评审有明确反馈，请你**收敛、务实地再回答一次**，重点是「如何提升实际效果」，而不是大工程重改造。不要调用工具、不要读文件、不要运行命令；只基于本文信息用中文 Markdown 回答，禁止编造未提供的数据。

# 一、用户反馈（本次评审必须遵守）

- 「不要过度优化，方案合理适用即可。」
- 「其实我更希望从谷歌 AI 拿到如何提升效果的建议。」
- 意思是：上一轮评审列了大量方法论/工程重改造（重写 4 卡卖腿标签模拟、双头两阶段模型、K 折集成+多模型、完整多窗 Walk-Forward 重建、6 个 P0 同时必修等），对当前阶段过重、过理想化；请重新筛选，给出**少量、低成本、单变量、能快速验证、最可能提高扣费后净效果的实用建议**。不要为了理论完美让所有改造一起上；但该说的正确性问题也要直说，并区分「不做会影响可信度/迟早要修」与「现在做属于过度优化」。
- 当前系统可用约束：所有重活只在 182 服务器跑；现有 13 个 48h 数据集（sellv2），训练/离线实验用 Python + XGBoost，几十分钟内可完成一次重训/阈值扫描；引擎/回测/虚拟都是 Rust，轻量改动可行但应避免大改 `ml-dataset` 主体或新增复杂模型架构；需要保留滚动窗协议（48h 窗、L=6、最终上线模型含最新窗）、同票数/同召回对比协议、防前视；old4 已被历史反复使用，只能作历史回归/冒烟，不作选型依据；最新 N1 已进入最终模型（当前在跑虚拟实验）。

# 二、原始方案关键事实速览

- 任务：BSC four.meme + flap 代币，买腿用 XGBoost 分数决策；买入后由 10 条固定卖腿管理退出。当前只跑虚拟、未开实盘。
- 买腿条件：`tokenAgeSec <= 60 AND mlEarlyScore >= 3.5467660427093506 AND taxRoundTripBps <= 600`；FA preFilter 使未持仓票 age>60s 不建因子。
- 交易配置：`taxFilter.maxRoundTripBps=600`（税档案缺失/>600 拒买）、`executionModel={enabled:true,delayBlocks:1,buyImpactBps:0,sellImpactBps:0}`、`perCardBNB=0.001`；买腿 cards=4（单票 0.004 BNB）、maxExecutions=1、signalGate maxTriggers=1/cooldown 3s。卖腿 10 条：stallStop 全清、hardStop −30%、毕业止盈、profit100（卖 1 卡）、entrySmallSellBundleExit、highProfitNoBackingExit、RSI 三腿（各 cards:1）、famousSellTopExit。
- 数据生成：Rust `ml-dataset` 逐 token 按链上真序回放，复用生产 FA/策略引擎；在买腿 debounce（200ms / maxWait 1000ms）fire 帧记录 533 键特征；标签=假设 fire 帧买 1 卡、按当前 10 条卖腿模拟退出（**1 卡全有全无：首条卖腿触发即 100% 离场，不模拟 4 卡/RSI 部分卖**），入场/出场用 executionModel（触发后下一块首笔同币 tick，无则回落触发价；impact=0）；`pnl_pct` 为 gross（不扣 1%×2 协议费与税）；窗口末 force_sell。特征离线存 float32；引擎因子 f64。
- 数据过滤：`ml-dataset` 收集阶段按 taxFilter 直接跳过税档案缺失/read_status≠ok/>600bps 的 token：最新 N1 窗 seen 18,256 → skip 9,208（50.4%）→ processed 9,048。当前训练 token 税率分布：0bps 13,668、200bps 8,637、100bps 7,070、600bps 3,017、400bps 1,923、500 231、300 119 等（历史窗间税率分布漂移很大：早期 T0 零税约 75% vs 旧训练窗约 5.9%）。
- 当前最终模型 v2（`c50_base_r1h1_roll_v2_20270102`，2027-01-02 10:42Z 训练完）：
  - 训练窗 L=6：`w1,w0,wp1,g13-trunc,T0,N1`（N1=12-31 10:16Z~01-02 10:16Z；窗口间有 0~9h20m 空洞，w0/wp1 与 g13-trunc/T0 在边界相接）；训练合计 387,544 帧 / 34,715 token（age≤60、tax ok & ≤600），平均 11.2 帧/token；
  - 测试 old4 g01~g04：115,147 帧 / 11,786 token（历史回归，不是干净 OOS，历史上被多次用于选型）；
  - 96 特征 = 旧 top80 + r1 新增 16 个已有 533 FA 键（全部是数值/聚合 FA 因子；**不含** `sinceLaunchTrades`、`tradeCount`/裸 `tradedBlkCount`、5 个税率键、`token_type` one-hot、`tradable_age_sec`）；包含 tokenAgeSec、tradesPerSecSinceLaunch、holdersExSybil、top3HolderShare、actBuyBnb/actNetBnb、chg3Pct/chg30Pct、famous*、machineNetBuy180、blockVol* 等；很多 BNB 绝对量特征。
  - 目标：`reg:squarederror`，标签 clip [-50,+50]（c50），行等权；eta=0.05 depth=6 min_child_weight=30 subsample=0.8 colsample=0.7 lambda=5 hist；4 折 token 分组 OOF（`uid=window|token`，sha1("42:{uid}")%4），每折 early_stopping_rounds=100(RMSE)；best_iters=[93,51,66,37]，中位数 59，全量模型重训 59 棵；导出自定义 JSON（base_score=-2.4354, 59 trees, 96 features），引擎逐树推理、NaN 走 missing 子节点 m。
  - 阈值 = OOF **全部帧预测**的 0.95 分位 = 3.5467660427093506；OOF 选 19,379/387,544 帧（5% 帧）= 2,116/34,715 token（6.1% token）；线上每 token 首帧 ≥阈值买入 1 次。
  - 也训练 c200_base（clip[-50,200]）作对照：q0.95 old4 test 579 票/mean 12.06%/胜 54.9%；c50 q0.95 old4 test 448 票/10.78%/54.2%（当前仍选 c50，因历史稳定性/覆盖选择）。
- 当前 v2 结果：
  - OOF q0.95：2116 token / mean +7.98% / 中位 +2.30% / 胜 59.59% / 6/6 窗正（N1 232/5.09/58.2%；T0 354/5.23/55.1%；g13-trunc 328/5.98/56.7%；w0 565/10.73/64.8%；w1 339/11.89/62.5%；wp1 298/6.03/56.0%）；旧窗指标明显高于新窗。
  - old4 标签 test：448 票/10.78%/中位 0.79/胜 54.24；
  - old4 引擎回测（已扣协议费+税、executionModel、完整性 0/0/0）：**440 票 / 胜 33.86% / 净 +0.114045 BNB / 花费 1.80938 / ROI 6.30%**；上一版 roll N0 398 票/35.93%/+0.125740/7.69%；r1 old4 464 票/38.79%/+0.140550/7.37%。
  - 阈值参考（v2 c50）：q0.90 4331 票/mean6.21/胜49.9%；q0.93 3009/7.37/54.5%；q0.97 901/7.89/64.6%；q0.98 472/8.28/70.3%。
- 已实测的一致性问题：
  1) 因子值在线/离线匹配（g01-g04 旧基线 398 + v2 440 信号数值 0 不一致，max rel 5.9e-8），但引擎 f64 打分 vs 离线 f32 存储导致分数差>1e-4：v2 24/440、max diff 0.765、**8 次跨阈值翻转**；旧基线 12/398。
  2) N1 用 16 个 token 前缀分片 `--only-token` 并行构建，FA 全局可变状态 `wallet_first_seen_ms` 被分片破坏：219 信号中 6 个信号的 `tail12NewWallet1d/tail4sNewWallet1d/tail12NewWalletShareBnbPct` 不一致，19/219 分数差>1e-4、8 次翻转、max diff 2.51。当前 v2 模型已用该 N1 数据集。
  3) 虚拟 vs N1 离线：28 信号匹配 25/28，75 数值对不一致，10 分数差>1e-4，3 次翻转，max diff 2.79。
  4) 虚拟 be20d59c vs 同窗回测 e1288d88（旧基线，同策略）：虚拟已平仓 28 票/胜 46.43%/+0.001115 BNB vs 回测 33 票/36.36%/-0.0020/ROI -1.44%；重叠 27/28；回测多 6 票全为 flap 税币（虚拟有 token_create 但无 BUY 信号，合计净 -0.002409）；27 重叠票仅 11/27 净额一致；根因未完全定位（flap 税率同步事件已在 T581 修复过，虚拟-回测仍有差异）。
- 已做归因与负结果（不要原样重复）：
  - bad_buy（旧 roll N0，old4 引擎 398 票）：crash 42 票（10.6%）净 -0.0558（占亏损 45.8%），买后 60s 最高仅 1.02~1.25× entry；flat 125 票净 -0.0235（固定成本中位 ~5.9%）；bleed 88 票净 -0.0425（gross 中位 -6.1%）；旧 roll score 对 winner 的 AUC 0.470（r1 0.554）；flat 票中位 score 4.51/5.13 高于 winner 4.45/4.43；late crash 中位 age16s、chg60Pct 131%、athVsLaunchPct 152%、holdersExSybil 25、maxBlockBuyWallets 7。
  - missed_good（用户新口径：token_profiles 非流水盘系列 + max_change≥100% + 持续增长 S3 + 可行入场 age≥3s）：old4 好票 472 张，已买 24，strict_missed 448；441/448（98.4%）模型分全程低于阈值；missed 峰值年龄中位 190.5s；age 3~30s 可行入场候选未落地；214/444 被旧 1 卡标签的 stall/RSI 早卖截断为 label<50%；单降阈值 T=3.3 只捞 11/448（已否定）。
  - 目标/标签实验：r3 winprob 分类/下跌权重/非对称 clip[-50,25] 全部 FAIL；r5 净标签（扣协议费+税）Stage-S 过但 old4 net mean 降 5.09pp/4 窗均降 REJECT；r4 40 个新 FA 候选因子均未超 533 现有键且高共线（r 0.94~1.00）REJECT。
  - 特征/数据探索：union50（`age<=60 OR sinceLaunchTrades<=50` 合集）训练行+62.4% 但 token 仅+1.8%，同票数下更差（old4 同票数 mean 10.15 vs 13.11；引擎 435票/32.6%/+0.0824/ROI4.62% vs 基线 398/35.9%/+0.1257/7.69%）；在 union 上重选 top96 更差（matched mean 6.82%、age>60 占 47.9%）；单独 trade<=50 高召回但均值低，同召回低票数时弱于 age<=60。
  - SeqModel v1（原始事件 4 元组 GRU/TCN）：MSE 头部失效（同票数胜率 26%）；BCE 胜率可但收益均值 +1.3~2.4% 远低于 XGB +8.93%，p25 亏 -18~-23%，未进生产。
  - 卖侧 r2 残余保护探针（tokenCards<=3 AND profit<=-20 AND peakProfitPct<=40）：old4 +0.00145 但独立 4 窗负，REJECT。
  - 噪声/选择：old4 被反复消费；最新 N1 已入最终模型是 in-sample；严格 forward 只有历史窗口外围且样本小；r1/roll 模型在 old4 上约 398~464 票。
- 当前对比/流程规范：同票数/同召回对齐；滚动 L=6/48h/purge 1h；最终上线模型必须含最新完整窗。

# 三、上一轮 Google AI 评审的要点（供你复盘、精选与纠偏）

- 总体：工程基建 7/10、方法论与线上保真度 4/10，不具备实盘条件；三大硬伤=近期净 Alpha 近零/负、目标-标签-决策-业务四重错位、离线/回测/虚拟链路分裂。
- P0：① 虚拟 vs 回测不一致（疑 tax PIT 竞态/wall-clock vs block_time/全局状态历史）；② N1 前缀分片污染 `wallet_first_seen_ms`，且 taxFilter 跳过 50.4% 未喂全局状态；③ 离线 f32 vs 引擎 f64 致 8/440 跨阈值翻转，Rust 推理强转 f32+零翻转 CI；④ 1 卡早卖标签 vs 线上 4 卡 RSI 部分卖不一致 + clip[-50,+50] 压平右尾，建议 4 卡真实路径标签 + 放宽右尾稳健目标（Pseudo-Huber/asinh 或双头：爆发头 P(gross>25~30%) + 风险头 P(crash≤-15%)）；⑤ gross 标签 + 0~600bps 同门槛，建议模型继续预测毛收益、决策层显式扣协议费+税+滑点；⑥ 4 折随机 token CV + old4 过拟合 + 单窗低功效，建议完整多窗 Walk-Forward（每折过去 L 窗训练→紧邻下一窗 OOS 引擎回测）+ purge 1h + 滑点敏感性 + Bootstrap。
- P1/P2：executionModel 0 冲击/回落触发价过乐观（加滑点矩阵/gas）；阈值三重偏差（帧分位/4折树数差异 2.5 倍混池/OOF阈值套 full 模型，建议 K 折集成直接上线 + 按每 token 首触发覆盖率校准阈值 + 校准 E[gross] 后扣成本）；行等权多帧自相关使 min_child_weight 失效（建议 w=1/N^α, 帧抽稀）；生命周期 DGP 混杂（1s 狙击 vs 16s 追高），建议双买腿拆分（狙击腿 + 慢热腿 5~300s 配宽卖腿）；taxFilter 50.4% 需拆三类原因并试图挽回缺失低税票；缺 token_type（four.meme/flap，回测多出的 6 票全 flap 税币且全亏）、sinceLaunchTrades、tradable_age_sec 及 BNB 绝对量相对化；特征共线 0.94~1.0 重选不稳；窗口采集空洞/窗口末 force_sell 边界；59 树阈值敏感/漂移监控。
- 它建议的 5 个最小实验：1) 一致性止血+剔除脆弱全局状态特征 A/B；2) 决策层显式扣已知成本+平台/税率分桶（零重训）；3) 核心狙击区提纯（age<=10s 或追高高门控）；4) 4 卡真实路径标签+右尾稳健目标+次线性加权；5) 补关键上下文/相对化特征+拆解 taxFilter 丢失构成。
- 它建议 Top 3 修复：① 离线-回测-虚拟一致性；② 重构标签/目标为 4 卡+右尾+决策层扣成本；③ 极早期狙击核提纯+慢热独立腿+完整 Walk-Forward 取代随机 CV/old4。

# 四、请你本次回答的结构（聚焦「实用提升效果」，避免过度优化）

请明确记住：用户不想大改大建，要的是**性价比最高、合理适用、能提升线上实际效果**的建议。请按以下结构用中文 Markdown 回答：

1. **上一轮评审的自我复盘与筛选**：
   - 哪些是「必要且低成本、应尽快做」（正确性/可信度/一致性）；
   - 哪些是「对提升效果可能有用但成本高/属于中期」；
   - 哪些是「过度优化、现在不该做或风险大于收益」（请直说，包括你自己上一轮提过的建议）以及原因；并指出上一轮可能的事实/推断错误或夸大之处。
2. **提升效果的核心建议（≤5 条，按预期净收益/成本排序）**：每条必须给出：
   - 【机制/预期为何能提升扣费后净 ROI/净额/胜率】；
   - 【最小改动】尽量复用现有 533 特征/现成训练脚本/策略包条件/轻量 Rust 修复，不改 ml-dataset 大结构、不上新模型架构；
   - 【与已否证方向的区别】（若与 r3/r5/r4/union50/seq 等相近，说明新角度）；
   - 【最小验证实验/成功标准/工作量】。
3. **优先级与执行顺序（1~2 周内）**：如果一周内只能做 **1 件正确性修复 + 2 件效果提升改动**，分别是什么？为什么？给出每天/每次实验的具体动作顺序与「不要做什么」。
4. **关于以下高争议建议的务实判断**：
   - 4 卡真实标签重写：现在是否值得做？可用什么低成本替代或前置检查先判断其影响比例？
   - c50→c200/放宽右尾/Pseudo-Huber/双头模型：是否必须？推荐最小可行改动是什么？
   - 阈值与决策层扣税费：用哪种最简方式实现（如已在 OOF 校准 E[gross]？AUC/校准表？动态阈值表达式？按税率分桶？），预计提升幅度怎么估？
   - 训练/验证协议：在当前 13 窗、L=6、old4 已污染、N1 已进最终模型的现实下，如何用最低成本获得可信的改进判断（不一定全套 walk-forward）？
   - taxFilter 50.4%：先查什么？如果主要是缺失/延迟，修复 ROI 如何验证？
5. **一句话总结**：对「不要过度优化、方案合理适用」的目标，当前最该先做的 3 件事。
