你是资深量化/机器学习研究员（同时精通链上交易、时序风控与严谨的实验方法论）。请审查下面这套「BSC meme 币早期买点 XGBoost 模型」的整体实现方案，找出**问题、风险、方法论偏差**，并给出**可执行的提升空间与优先级**。不要调用工具、不要读文件、不要运行命令；只基于本文内容用中文 Markdown 回答，禁止编造未提供的数据。

# 一、业务目标与当前形态

- 场景：BSC 链 four.meme + flap 的 meme 币自动交易引擎（Rust）。目标是买入代币创建后早期的买点，持有后由固定卖腿策略管理退出；策略整体是「1 条 XGBoost 买腿 + 10 条卖腿」。
- 当前上线形态：仅虚拟实验运行（未开实盘）。每个 tick 引擎用生产因子聚合器（FA）生成 ~533 个因子，XGBoost 模型在买卖评估前注入合成因子 `mlEarlyScore`；策略包买腿条件：
  `tokenAgeSec <= 60 AND mlEarlyScore >= 3.5467660427093506 AND taxRoundTripBps <= 600`
- 实验配置还开启：`taxFilter.maxRoundTripBps=600`（税率档案缺失/非数值/>600bps 一律 fail-closed 拒买）、`executionModel={enabled:true,delayBlocks:1,buyImpactBps:0,sellImpactBps:0}`、`positionManagement.perCardBNB=0.001`。
- 策略包买腿 `cards:4`（单票 4 卡 × 0.001 BNB = 0.004 BNB），`signalGate:{maxTriggers:1,triggerCooldownSec:3}`、`maxExecutions:1`。卖腿 10 条：stallStop（断流止损，全清）、hardStopLoss（-30% 硬止损）、graduationTakeProfit1、profitTakeProfit100（收益>100% 回踩卖 1 卡）、entrySmallSellBundleExit、highProfitNoBackingExit、rsiExhaustStall / rsiExhaustReversal / rsiExhaustLateReversal（三条 RSI 滞涨/反转腿，各 cards:1）、famousSellTopExit。
- 目标：在严格防前视/防过拟合的前提下，最大化扣费后净额、ROI、胜率与覆盖票数的平衡；最近一轮用户明确要求「对比必须同票数/同召回对齐」「最终上线模型训练集必须包含最新数据」「多轮迭代到瓶颈」。

# 二、数据流水线与样本构造

1. 原始数据：引擎内嵌 ANKR WSS 采集器实时落库 `wss_price_ticks`（UNIQUE(tx_hash,log_index)、含 block_number/log_index/block_time、sender_address/trader_address、bnb_amount、price 等）与 `wss_events`（token_create/graduation 等）；另有 `token_tax_profiles` 税率档案（buy/sell bps、protocolFeeBps）与离线 `token_profiles`（bsc-v3 分类，只用于分析，不进模型特征）。
2. 训练数据集生成器：Rust `ml-dataset`（`rust/crates/richer-backtest/src/ml_dataset.rs`），只读离线重放，**逐 token 按链上真序** `(block_number, log_index)` 回放 tick 经过生产同一套 FA 与策略引擎，在「买腿 debounce fire 帧」（200ms debounce / maxWait 1000ms）记录一帧：
   - 帧特征 = 该 fire_ts 时刻完整的 533 键 FA 因子表（含少量合成键，如 row 层 `tradable_age_sec/token_type`，但当前 96 特征里未使用它们）；特征矩阵以 float32 存 `features.f32.gz`（NaN 表缺失），行元数据 `rows.jsonl.gz`。
   - 帧标签 = 假设在 fire 帧买 1 卡，按当前策略包 10 条卖腿（含确认窗 debounce / 1s 断流扫描 / 毕业事件 / 窗口末强平）管理离场：
     - 入场/出场价都用 `executionModel`：触发块后 1 个块内首笔同 token tick（无则回落触发价），买卖 impact=0bps；
     - **1 卡全有全无**：任意卖腿首次触发即 100% 离场（`entry_cards:1`），不模拟 cards 部分卖；
     - `pnl_pct = (exit_price / entry_price - 1) * 100`；`fees: none (backtest accounting)`，即 **gross 标签（不扣 1%×2 协议费和代币税）**；
     - 窗口末未触发的持仓 force_sell 强平，pnl 用强平 tick 计算；无有效价帧标 no_price。
   - **数据收集过滤**：`ml-dataset` 按实验 `config.taxFilter` 在收集阶段直接跳过「税率档案缺失 / read_status≠ok / taxRoundTripBps>600」的代币（`tokens_skipped_tax_filter`）。例如最新 N1 窗：tokens_seen 18,256 → tokens_skipped_tax_filter 9,208（50.4%）→ tokens_processed 9,048。训练脚本之后再按同一规则过滤一次（剩余 100% 通过），所以模型训练只见过约一半的已创建代币。
3. 窗口与数据集：
   - 共 13 个时间窗（窗口间存在采集空洞）：old4 = g01/g02/g03/g04（2026-12-05 ~ 12-12，历史 OOS/回归测试，但历史上被反复用于模型/阈值选择）；滚动训练候选窗有 w1/w0/wp1/g13-trunc/T0/N1/g05/g06/N0 等。
   - 当前滚动协议：48h 窗、默认 L=6 个连续窗（≈12.7 天，≥50k processed tokens 门槛）、purge 1h、候选评估可留最近窗做严格 forward OOS、**最终上线模型必须用最新完整窗重训**（把最近窗纳入训练、最老窗滑出）。
   - 最新最终模型 v2（`c50_base_r1h1_roll_v2_20270102`，2027-01-02 10:38~10:42Z 训练）训练窗 `w1,w0,wp1,g13-trunc,T0,N1`（N1=2026-12-31T10:16Z~2027-01-02T10:16Z）。窗口时间与规模（`tokenAgeSec<=60` 过滤后）：
     - w1（12-20 14:40~12-22 14:40）45,657 帧 / 4,300 token
     - w0（12-23 00:00~12-25 13:15）70,477 / 6,526
     - wp1（12-25 13:15~12-27 06:00）35,341 / 2,961
     - g13-trunc（12-27 09:00~12-29 08:00）70,344 / 5,832
     - T0（12-29 08:00~12-31 08:00）105,079 / 9,614
     - N1（12-31 10:16~01-02 10:16）60,646 / 5,482
     - 训练合计 **387,544 帧 / 34,715 token**（平均 11.2 帧/token；每 token 在 age≤60 内可产生多帧）
     - old4 测试（仅历史回归参考）：g01 19,393/2,012、g02 34,044/3,723、g03 19,521/1,703、g04 42,189/4,348，合计 **115,147 帧 / 11,786 token**
   - 训练 token 税率分布（v2 train）：0bps 13,668 token、200bps 8,637、100bps 7,070、600bps 3,017、400bps 1,923、500 231、300 119 等。历史记录显示税率分布随窗口漂移明显（早期 T0 零税代币约 75% vs 旧训练窗约 5.9%）。

# 三、特征体系（96 个模型特征）

- 当前 96 个特征 = 旧 top80 + r1 迭代新增 16 个已有 533 FA 键（基于训练窗 gain 选择；历史曾在不同窗/标签上重复做过多次特征重选，结果都不稳定）。
- 特征全部是 FA 聚合因子，分属价格/涨跌（chg3Pct、chg30Pct、max5sRisePct、max10sDropPct、athVsLaunchPct、dipReboundPct、riseSpeed…）、成交量/活跃（actBuyBnb、actNetBnb、actTotalBnb60Ex15Buy、buyVolumeBnbSinceFirstBigBuy05、buyCount60s、uniqueTraderCount、tradesPerSecSinceLaunch、blockVol*…）、持仓/筹码（top1/top2/top3/top5Holder*、holdersExSybil、bigHolderShare、devHoldSupplyPct、freshWalletHoldPct、bigBuyersHeldDust…）、捆绑/机器/famous 钱包（famous* 系列、machineNetBuy180、launchBundleWave*、bundled*、washWalletCount…）、年龄（tokenAgeSec）等。
- 完整 96 特征清单：
  `bundledAvgTradeBnb300, tradedBlkCountSinceFirstBigBuy08, holderTrendStrengthScore, buyVolumeBnbSinceFirstBigBuy05, top3HolderShare, holdersExSybil, freshWalletHoldPct, famousScalperBuyN, devHoldSupplyPct, counterpartyOverlapRate, firstBlockBuySupplyPct, top2HolderSupplyPct, curBlockSellSharePct, tradedBlkCountSinceFirstBigBuy05, machineNetBuy180, chg3Pct, gmgnRouterBuySharePct, launchBuyBundleWaves, recentSmartSellBnb, buyCount60s, launchToFirstBigBuy05Sec, famousFollowSlotMaxWallets, famousSwingSinceBuySec, microBundleBlockCount, launchFirstWaveWallets, maxBlockBuyWallets, graduationProgress, launchBundleWaveMaxBnb, maxBlockBuyBnb, famousSwingBuyBnb, launchFirstSecondBuyBnb, maxBlockRisePct, splitBuySharePct90, curBlockBuyBnb, buyVolumeBnbExSybil, bigHolderShare, famousPartialBuyN, recentFamousSellBnb, uniqueTraderCount, athVsLaunchPct, max5sRisePct, minVsFirstPricePct, famousCopyWalletSupplyPct, max10sDropPct, maxSingleBuyTickBnb, famousLifetimeBuyBnb, bigBuyersCount, washWalletCount, smartInflowReady, actTotalBnb60Ex15Buy, lifetimeBuyVolumeBnb, bigBuyersHeldDust, launchMaxPullbackPct, maxCopyWalletHolderCircPct, firstBlockBuyTotalBnb, bundle4WalletPerWalletMedianBnb, firstBlockBuyMaxWalletBnb, dumpingBuyerMaxBuyBnb, top1HolderSupplyPct, launchToFirstBigBuy08Sec, microBundleBlockStreak, peakMcapBnb, famousHolderHoldSharePct, athVsFloorPct, dipReboundPct, top2BlockBuyBnb, upLegNetBnb, tinyBuySharePct60s, famousPartialBuyBnb, sbEqBnbPairSellSharePct, maxTickGapAfter20TradesSec, bundledEffBuyers300, top5HolderShare, splitBuyBnb90, holderFastDrawdownHit, launchPostFirstSecondMaxWalletBuyBnb, secSinceOrganicShape, sbEqBnbPairCount, launchBundleWaveMinWallets, smallBundle5WalletBuyerSharePct, actNetBnb, actBuyBnb, tokenAgeSec, tradesPerSecSinceLaunch, riseSpeed, chg30Pct, top1HolderCircPct, top3BundleClusterHoldCircPct, maxBlockBuyCircPct, gmgnUserPct, blockVolLastBnb, blockVolMa3Bnb, blockVolShrinkPct, tail12NewWallet1d, tail12NewWalletShareBnbPct, buyAmountCoreRatio`
- 已知**不在**当前 96 特征中的相关键：`sinceLaunchTrades`（买腿条件里不用，但卖腿和 tradecap 探索用；在 union 数据上按 gain 排第 163/377 未入选）、`tradeCount`/`tradedBlkCount` 裸键、5 个税率键（buyTaxBps/sellTaxBps/taxRoundTripBps/isTaxToken/protocolFeeBps，进入 FA 和过滤但不作为模型特征——历史 T568 尝试把税率特征直接喂模型显著退化，因训练/测试税率分布漂移）、`token_type` one-hot、`tradable_age_sec` 行字段。
- 训练前特征清洗（历史 T565）：去掉绝对价/时间/market 截面键、缺失>99.5%、常量等，从 533 缩到 ~377 候选，再选 96。

# 四、模型训练协议

- 模型类型：XGBoost 回归 `reg:squarederror`（不是分类/排序模型）。当前最终版只使用 `c50_base`（标签 clip [-50, +50]）；训练脚本同时训练 `c200_base`（clip [-50,+200]）作对照，但当前基线选 c50。
- 超参：eta=0.05, max_depth=6, min_child_weight=30, subsample=0.8, colsample_bytree=0.7, reg_lambda=5, tree_method=hist, nthread=4, num_boost_round≤2000。
- 样本权重：**行等权（row-uniform）**（此前 T562 曾 token 等权，每 token 总权重 1，效果显著更差，已弃用；因为决策是针对每一帧/每个触发点）。
- 交叉验证：4 折 **token 分组 OOF**（`uid = window|token`，`fold = sha1("42:{uid}") % 4`），每折用其余 3 折训练、留出折验证，`early_stopping_rounds=100`（RMSE）。v2 四折 best_iters = [93, 51, 66, 37]，中位数 59，全量模型用 59 棵树在全训练集重训；自定义 JSON 导出 `{base_score, features[], trees[].nodes[{f,t,l,r,m,v}]}`（v2: base_score=-2.4353914, 59 trees, 96 features）。
- 阈值：`threshold = np.quantile(OOF 全部行预测, 0.95) = 3.5467660427093506`（**帧分位**，不是 token 分位，也不是按 ROI 最优选择）；OOF 选中的帧 = 19,379 / 387,544（约 5% 帧），对应 2,116 / 34,715 token（约 6.1% token）。上线后再由策略包买腿固定该阈值。
- 预测推理：引擎/离线都是逐树遍历，缺少值（NaN）走节点的 missing 子节点 m；分数 = base_score + 所有树叶值。
- 历史超参/目标迭代：曾尝试 c200 clip、d5/d7/mcw10/eta0.03 等（T566）；c50 q0.95 是早期 old4/T0 实验选定并沿用的，不是本轮预注册最优。阈值/q 值曾多次扫描；同一批 old4 被多次使用，存在模型/阈值/特征选择偏差。
- 训练/验证环境：182 服务器 Python + XGBoost；脚本 `scripts_tax/ml_early_tax_sweep.py`（T568 版）；结果 JSON 存全量 q0.80~0.98 扫描；模型 JSON 导出后 Rust 引擎用自研推理器加载。

# 五、阈值与决策规则（训练/服务衔接）

- 买腿条件：`tokenAgeSec <= 60 AND mlEarlyScore >= threshold AND taxRoundTripBps <= 600`；FA 另有 preFilter：从买腿 condition 提取 age 区间，未持仓票在 age 上限 60s 之前才进因子构建（出窗不 build）。
- 引擎对每个 token 每当因子更新触发买腿评估：score 首次 ≥ threshold 且过 taxFilter 等门即买 1 次（maxExecutions=1、signalGate.maxTriggers=1、冷却 3s）；买入 4 卡 × 0.001 BNB。
- 线上/离线一致性：模型特征来自实时 FA 因子表（f64）；离线数据集特征矩阵存 float32；引擎打分公式为 f64 遍历树节点 `val < t -> left else right`，NaN -> m。

# 六、当前结果（v2 最终模型，2027-01-02）

## 6.1 训练/测试指标

- OOF（q0.95 阈值，按每 token 首个 ≥阈值帧统计）：2116 票 / mean +7.98% / 中位 +2.30% / 胜率 59.59% / p25 -4.51% / 6/6 窗正：
  - N1 232 票 / +5.09% / 胜 58.19%；T0 354/+5.23%/55.08%；g13-trunc 328/+5.98%/56.71%；w0 565/+10.73%/64.78%；w1 339/+11.89%/62.54%；wp1 298/+6.03%/56.04%。
- old4 标签 test（历史回归，不代表严格 OOS）：448 票 / mean +10.78% / 中位 +0.79% / 胜 54.24% / sum +4830.6；g01 58/+7.50/51.7%，g02 133/+8.74/46.6%，g03 62/+14.25/64.5%，g04 195/+12.05/56.9%。
- old4 引擎回测（含实际协议费+税、executionModel、perCard=0.001、完整性三条 0/0/0）：**440 票 / 胜 33.86% / 净 +0.114045 BNB / 花费 1.80938 / ROI 6.30%**。上一版基线（N0 窗、398 票）为 **398 票 / 35.93% / +0.125740 BNB / ROI 7.69%**。
- 历史对照（均 old4 引擎）：r1（未滚动、train9，96 特征 q0.95）464 票/38.79%/+0.140550/7.37%；roll N0 398/35.93/+0.125740/7.69%；roll N1 v2 440/33.86/+0.114045/6.30%。近窗指标比老窗明显低（N1 OOF 5.09% vs w1 11.89%）。
- 其他阈值参考（v2 c50）：q0.90 4331 票/mean 6.21%/胜49.9%；q0.93 3009/7.37/54.5%；q0.97 901/7.89/64.6%；q0.98 472/8.28/70.3%（5/6 窗正）；q0.95 是当前选择（覆盖票数 ~6% token）。
- c200_base 参考 q0.97：old4 test 272 票/+17.05%/58.1%（但覆盖低；历史多种子/阈值选择后仍选 c50 q0.95 作基线）。

## 6.2 已知一致性问题/工程问题（已实测）

1. **引擎 f64 vs 离线 f32 特征精度导致分数漂移**：因子值本身在 g01-g04 的 398（旧基线）/440（v2）信号上精确匹配（最大相对差 5.9e-8，数值不一致对数 0）；但引擎用 f64 原值打分、离线特征存 f32，树分裂阈值邻近处分支翻转：旧基线 12/398 分数差>1e-4（max 0.577），v2 24/440 差>1e-4（max 0.765）、其中 **8 次跨阈值翻转**（离线分低于阈值而引擎分 ≥ 阈值）。
2. **N1 前缀分片构建引入状态不一致**：N1 数据集为提速按 token 地址前缀 `0x0..0xf` 拆成 16 个 `ml-dataset --only-token` 分片并行再合并；FA 的 `wallet_first_seen_ms` 是全局可变状态，分片后 `tail12NewWallet1d / tail4sNewWallet1d / tail12NewWalletShareBnbPct` 三个因子与全局重放不一致：219 个引擎信号中 6 个信号、38 个数值对不一致；19/219 分数差>1e-4，8 次阈值翻转，max score diff 2.51。
3. **虚拟 vs N1 离线**：窗口内 28 个虚拟信号匹配 25/28，75 个数值对不一致，10 个分数差>1e-4，3 次阈值翻转，max score diff 2.79（含实时/重放 tick 差异与动态 first-seen）。
4. **虚拟 vs 同窗回测不一致**：旧虚拟 `be20d59c`（02:17Z~10:16Z，已平仓）28 票 / 胜 46.43% / 净 +0.001115 BNB；同策略回测 `e1288d88` 33 票 / 36.36% / 净 -0.0020 / ROI -1.44%；重叠 27/28，回测多 6 票全部是 flap 税币且合计净 -0.002409（虚拟日志有 token_create 但无 BUY 信号），27 张重叠票只有 11 张净额完全一致。根因尚未完全定位（涉及实时 tick 路径/特征时序/税档案时序等）。

# 七、已做的归因诊断与负结果（避免重复无效建议，但欢迎指出新角度）

## 7.1 bad_buy 诊断（r6 旧基线 roll N0，old4 OOS 398 票）
- crash（硬止损或 gross≤-15%）42 票（10.6%）净 -0.0558 BNB，占亏损额 45.8%；买后 60s 最高价仅 1.02~1.25× entry，属买在拉升末端/接盘；flat 125 票（净 -0.0235，固定成本 2% 协议费+税约 5.9%）；bleed 88 票（净 -0.0425，中位 gross -6.1%）。
- 旧 roll 模型在 old4 上 score 对 winner 的 AUC **0.470**（无排序力），r1 模型 old4 AUC 0.554；flat 票中位 score 4.51/5.13 反而高于 winner 4.45/4.43 → 分数分桶非单调、调阈值不可靠。
- late 追高 crash 买点特征：age 中位 16s、chg60Pct 131%、athVsLaunchPct 152%、maxBlockBuyWallets 7 vs winner 1、holdersExSybil 25 vs 1。

## 7.2 missed_good 诊断（用户 2027-01-02 新口径）
- 好票定义：`token_profiles` bsc-v3 排除 wash/high_mcap_wash/pump_dump/low_activity + 最高涨幅 `max_change_percent≥100%` + 持续增长 S3（`dur_keep50≥10s` ∧ 连续≥2 块守住峰值 50% ∧ final/peak≥0.25 ∧ rise_blocks≥2）+ 可行入场 age≥3s（gain≥50% ∧ p/peak≥0.30）。
- old4 好票 472 张：已买仅 24 张（captured 9 / under_captured 15）+ **strict_missed 448 张**；**441/448（98.4%）模型分全程低于阈值**（max score 中位 -0.07、p95 2.89、p99 3.46 vs 阈值 3.896），age≥5s 跨阈 0；missed 好票峰值年龄中位 **190.5s**（[0,2)/[2,5) 均 0）→ 大量好票发生在 `tokenAgeSec<=60` 门之后；age≥3s 可捕获涨幅中位 111.6%，50%+ 入场窗中位开放到 244s。
- 214/444 missed 的旧 1 卡标签 <50%，因 stall/RSI 卖腿在到达峰值前早卖截断；降阈值到 3.3 只捞回 11/448（2.5%）且精度更差（已否定）；分析提出 MG-H3「可行年龄 3–30s 独立买腿/新 pointType」但尚无干净单因子阈值（healthy_other 中位净 -3.0%/胜 29.1% 为差票基准）。

## 7.3 已试过并否决/未晋升的候选（勿原样重复）
- r1 96 特征（old top80+16）上线后被滚动重训 N0/N1 取代；r1 old4 新进 186 票均值仅 1.66%、LOOW 4/4 负（质量存疑，后被用户裁定上线过，但后续滚动版 old4 指标回落）。
- r2 卖侧残余保护探针（`tokenCards<=3 AND profitPercent<=-20 AND peakProfitPct<=40`）：old4 +0.00145 BNB，fwd 0 触发，独立 4 窗负，REJECT。
- r3 训练目标：winprob 分类 / downside 权重 / 非对称 clip [-50,25]：均未过 Stage 门槛，REJECT。
- r4 40 个新 FA 候选因子（成本基础/流动性冲击/新钱包流入/头部持有人行为/买盘集中度）：AUC 未超过现有 533 键、高共线（r 0.94–1.00），4 折 CV AUC top80 0.5452 vs 全533 0.5554 vs top80+40 0.5491 → 不立项，REJECT。
- r5 成本感知/净口径标签：净标签显著提高胜率但净 mean -5.09pp、4/4 窗降；平盘加权 FAIL → REJECT。
- union50 探索（把 age 上限换成 `sinceLaunchTrades<=50`，或 `age<=60 OR trades<=50` 合集）：
  - 单 trade<=50 高召回（old4 1206 票）但 mean 8.53% vs 对照 459 票 13.67%；同召回（~1000 票）时 old4 +9.76% vs 对照 +8.76%，但低召回 ~450 票时对照明显更好（13.47% vs 10.74%）；阈值调优 q0.97/q0.98 可提高自身 ROI，但同票数仍低于 age<=60 对照，且 OOF 无法预注册选出好阈值；N0 多数阈值 net 为负或小样本。方向保留 TC-50 高召回/慢热第二腿候选，未晋升。
  - union 训练数据（给 T592 探索）：train rows 379,985 → 616,894（+62.4%），tokens 34,083 → 34,709（仅 +1.8%，新增主要是同 token 的晚龄帧，相关性高、独立信息少）；同票数 old4 399 票下 union 模型 mean 10.15% vs 基线 13.11%；old4 引擎 union q0.97 435 票/32.64%/+0.0824/ROI 4.62% vs 基线 398 票/35.93%/+0.1257/7.69%；在 union 分布上重选 top96 特征后更差（matched399 mean 6.82%、age>60 占比 47.9%）；union 模型选票 age 中位 11.0s vs 基线 1.1s。归因：新增行非独立 + 等权稀释 + 模型看不到 sinceLaunchTrades 等门控变量 + 晚龄质量差。
- 原始事件序列模型（SeqModel v1，隔离实验）：只用 BSC 原始事件四元组（side/amount/dt/wallet hash）1 层 GRU/TCN；同帧同标签同 4 折 token 分组；MSE 整体 Spearman 接近 XGB（0.2375 vs 0.2431）但头部完全失效（OOF 同票数胜率 26% vs 61%）；BCE 分类胜率恢复（同票数 59~62.5%）但收益均值远低于基线（+1.3~2.4% vs +8.93%），p25 亏损尾部大（-18~-23% vs -3.3~-4.4%）；在 XGB 选票内做序列分数门控也无稳定 ROI 收益。结论：纯序列模型不敌 XGB，未进生产。
- 新数据/新窗口：数据采集窗口有空洞；近期窗口指标衰减（r1 N0 OOS 222票/32.4%/+0.0083/ROI 0.91%）；需要独立严格 forward 验证资产。

# 八、当前流程与约束

- 滚动训练协议（T584/T586）：48h 窗、L=6、purge 1h、新窗严格 forward OOS 为主，滑出旧窗只作历史诊断；最终上线模型必须用最新完整窗重训（当前 v2 含 N1 截止 2027-01-02T10:16Z；检查时刻 10:59Z，10:16Z 后约 43 分钟新数据尚未入模）。
- 对比协议（T578）：任何候选与基线比较必须先同票数/同召回对齐（OOF 或预注册阈值），不能直接比不同阈值原始结果；TEST 上事后卡阈值只能标 post-hoc 诊断。
- 早期试验历史：T562 从规则表达式转为 XGBoost；T563 发现 token 等权是错误（改行等权、clip 分析、补 tokenAgeSec）；T565 新窗口划分；T566 阈值/超参扫描；T568 税率因子+训练剔除 >6%+扣费标签对照；T569 T0 入训练；T570 虚拟/回测对齐修复；T571 标签泄漏复审（时间隔离/标签打乱反证无泄漏）；T572 实验级 taxFilter；T573 执行价模型 next-block + 冲击 bps，标签重算与特征重选；T575 卖侧改变 + 标签 sellv2 重建 + RSI cards1 选择；T576 Alpha Loop 五轮全负；T583 r1 上线；T584~T586 滚动窗协议；T587 roll N0；T589 missed-good 新口径；T590 tradecap/union50 探索；T591 回退基线 + N1 重训 v2 + 一致性/虚拟核对。

# 九、请你重点回答（中文 Markdown，具体、可执行、不编造数据）

请按以下结构输出：
1. **总体判断**：这套方案成熟度如何？最大 3 个风险/硬伤是什么？
2. **问题清单（按严重度 P0/P1/P2）**：逐条写明现象、为什么是问题、可能影响、建议验证/修复方向。请特别检查（但不限于）：
   - 标签构造：1 卡全有全无 vs 线上 4 卡 RSI cards1 部分卖的不一致；gross 标签（无协议费/税）vs 实际扣费；executionModel 仅 next-block+0 冲击 vs 真实滑点；窗口末强平/毕业；卖出腿路径依赖；标签噪声与重尾/clip ±50；
   - 训练目标与决策目标错位：MSE 回归 vs 是否盈利/票级 ROI；行等权 vs 票级决策/重复帧相关；frame q0.95 阈值 vs token 级召回；每 token 多帧带来的选择/加权偏差；OOF 分位阈值与全量模型分数量纲差异；
   - 验证与选择偏差：old4 被反复选模型/阈值/特征；特征/阈值/超参/OOF 早停折内信息；多重检验；近期分布漂移（tax 分布、regime）；严格 forward 缺失；缺失留出窗/eval 样本量小；
   - 数据与特征：taxFilter 收集阶段丢弃 ~50% 代币（缺失档案/高税）造成的选择偏差和覆盖率问题；税因子入模漂移；sinceLaunchTrades 等门控变量不在特征中；缺失值 NaN 处理；f32 离线 vs f64 引擎；前缀分片导致 wallet_first_seen_ms 全局状态不一致；不同分片/虚拟/回测差异；
   - 工程/线上：模型文件自定义 JSON 推理是否与 XGBoost 完全等价（base_score、missing 分支、浮点）；阈值翻转敏感性；模型版本/sha/回滚；监控与再训练节奏；tax profile 异步竞态；虚拟-回测不一致原因；
   - 业务/风险：~50% 交易落在固定成本亏损（flat）、crash 集中在 late 拥挤追高、missed-good 大量在 age>60（模型/门都看不到）、只买 age<=60 的样本空间是否合理。
3. **提升空间与路线图**：按预期收益/实现成本排序，区分「立刻可做（高确定性）」「值得研究的中期方向」「不建议/已否证方向的新角度」。请具体到：标签/成本口径、样本权重/去相关、目标函数（回归/分类/排序/两阶段/分位数/多任务）、特征工程（含新数据源）、阈值与召回校准、模型/集成/融合、训练协议与统计功效、在线一致性工程。
4. **5 个最值得立刻做的最小实验**：每个给出【假设】【改动】【指标（含同票数/同召回对齐与严格 forward 协议）】【成功标准】【预期成本】。
5. **对若干关键问题的明确回答**：
   - 在当前 96 特征与数据规模下，XGBoost 回归 c50 是否合适？是否应换目标/换模型/加两阶段分类-回归/排序？
   - 样本单位到底应该用 frame 还是 token？如何同时解决多帧相关性和 engine 逐帧触发？
   - 阈值应如何选/校准才能匹配「每 token 首帧触发」的线上决策与目标覆盖率？
   - 如何修补/利用 ~50% tax 缺失或高税被丢弃的代币？该不该让模型看到 tax？如何应对税率分布漂移？
   - 如何安排训练/验证/滚动刷新，才能既包含最新数据又获得可信 OOS？old4 还能怎么用？
   - 当前最大的 3 个「不做就会持续复现」的坑是什么？如果只改三处，改哪三处？
