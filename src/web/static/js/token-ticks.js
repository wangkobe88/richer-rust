/**
 * Ticks 浏览页（/token-ticks?token=<address>，与实验无关）
 *
 * 移植自 pumpfun-wss-trader /token/:address（BSC 适配：block_number 聚合、BNB 计价、
 * BscScan 外链）；pumpfun 特有的钱包评分/trigger/庄散区块不迁（Solana 钱包画像体系，
 * richer-js 有独立 token-holders 页）。
 *
 * 数据源：
 *   - GET /api/token-ticks/info?token=X   代币基本信息（experiment_tokens 最近一条，可空）
 *   - GET /api/ticks?tokenAddress=X       全历史 ticks（UNIQUE(tx_hash, log_index) 全网去重，
 *                                         price_outlier=false、price_usd 非空口径）
 */
// T320 famous 行为分组口径（/static/js/famous_behavior.js，UMD：名单 behavior 段 → 钱包的分组中文名）——价格图
// famous 标记浮框的「分组: …」行（与 signals 页同款）。未加载=null：不出这一行
const FAMOUS_BEHAVIOR_INFO = typeof FamousBehavior !== 'undefined' ? FamousBehavior : null;

class TokenTicksPage {
  constructor() {
    this.tokenAddress = new URLSearchParams(window.location.search).get('token') || '';
    this.lifecycleExperimentId = new URLSearchParams(window.location.search).get('experiment') || '';
    this.tokenInfo = null;
    this.chart = null;
    this.candleChart = null;   // 区块 K 线主图（candlestick）
    this.volumeChart = null;   // 区块 K 线副图（成交量 bar）

    // 代币生命周期类别与核心指标（与信号页同款：类别色带 + 动态 RSI 折线；数据源 /api/token-lifecycle）
    this.lifecycleChart = null;
    this._lastLifecycle = null;   // 生命周期分类 API 返回（init 拉一次）
    this._lifecycleSegments = [];
    this._lifecycleRsiSeries = [];
    this._lifecycleHoverTime = null;
    this._lifecycleWindow = null;
    this._lifecycleSignals = [];  // ticks 浏览页无交易信号：恒空
    this._lifecyclePatternTypes = [];   // patternType 定义（patternPoints 随生命周期 API 返回）
    this._lifecyclePatternPoints = [];  // BUY 信号点位模式点
    this._lifecyclePatternEvalAll = [];    // 全生命周期逐帧评估命中（当前 patternTypes 配置）
    this._lifecyclePatternEvalPoints = []; // 当前窗口内逐帧命中点
    this._lifecycleSellPatternTypes = [];
    this._lifecycleSellPatternPoints = [];
    this._lifecycleSellPatternEvalAll = [];
    this._lifecycleSellPatternEvalPoints = [];
    this._chartWindow = null;     // 当前展示 ticks 的时间窗（生命周期图 X 轴跟随）

    // ⭐ famous 钱包名单（/api/rosters/famous-wallets，famous-copy-wallets.json 同源）：
    // 价格图 famous 操作标记的数据源（与 signals 页同款）；null=未加载/拉取失败
    // （零标记 fail-open 不阻塞主图）
    this._famousWallets = null;
    this._famousProfiles = null; // addr → GMGN 身份档案（twitter_username 等，可缺席）
    this._famousRosterPromise = null;
    this._famousBehavior = null; // T320 分组查询表（FamousBehavior.normalize 产物）；null=名单无 behavior 段 / 口径模块未加载 → 浮框不出分组行

    // 🧠 聪明钱钱包名单（/api/rosters/smart-money-wallets，smartmoney-accum.json 同源）：
    // 价格图聪明钱操作标记（与 signals 页同款）；null=未加载/失败（零标记 fail-open）。
    // 与 famous 分层：famous 名单优先——交集钱包行归 famous 气泡，聪明钱标记跳过防双计
    this._smartWallets = null;
    this._smartProfiles = null; // addr → { twitterUsername, tags, hits, usd }（可缺席）
    this._smartRosterPromise = null;

    // ⚙️ 机器钱包名单（/api/rosters/arb-bot-wallets，gmgn_wallet_profiles tags
    // arbitrager/sandwich_bot/wash_trader——T198/FP30 arbBot 集同口径）：
    // 价格图机器钱包操作标记（与 signals 页同款）；null=未加载/失败（零标记 fail-open）。
    // 优先级链尾：famous > 聪明钱 > 机器（交集钱包行归上层标记防双计）
    this._arbBotWallets = null;
    this._arbBotProfiles = null; // addr → { tags, buyCount, sellCount, tokenNum, winrate, realizedProfitUsd }
    this._arbBotRosterPromise = null;

    // 🎯 钱包聚焦（与 signals 页同款）：点击气泡=聚焦该钱包全部交易（其它灰淡、
    // 命中放大 1.4x + 聚焦信息条），再点/点空白/✕ 取消；null=未聚焦。
    // 时间窗/筛选切换重渲染后聚焦跟随（新数据集对象重建，缩放重放+统计按新窗重算）
    this._walletFocus = null;

    // BP 测试集点位（?bp=<setName> 直达；2026-11-05 BP3）
    this.bpSetName = new URLSearchParams(window.location.search).get('bp') || '';
    this.bpPoints = null;      // 当前 token 的点位（[{pointId, source, signalInfo, anchorTickCount, forwardReturns, ladder, ...}]）
    this.bpSetMeta = null;     // {name, builtAt, sampleRule, counts}

    // ⏱ URL 直达时间窗（?within=<秒>）：只显示代币发出后 N 秒内的 ticks——打开即应用，
    // 输入框同步回填（2026-12-09 用户「ticks 页面增加一个 ticks 时间范围的参数」：
    // 信号页时间跨度太久看不清前期形态，看买点前形态一律用 ticks 页 + 本参数）。
    // 非法值（非正数/NaN）=忽略，等同不带参数
    const withinRaw = new URLSearchParams(window.location.search).get('within');
    const withinNum = withinRaw != null ? Number(withinRaw) : NaN;
    this.urlWindowSec = (withinRaw != null && withinRaw.trim() !== '' && Number.isFinite(withinNum) && withinNum > 0) ? withinNum : null;

    // 交易明细
    this.currentPage = 1;
    this.pageSize = 50;
    this.totalTicks = 0;
    this.filters = { tradeType: 'all', from: '', to: '' };
    this.tickWindowSec = null;
    this.firstTickTime = null;   // 首个 tick 时间（时段基准）
    this.firstTickBlock = null;  // 首个 block_number（区块序号基准）

    this.init();
  }

  async init() {
    if (!this.tokenAddress) {
      document.getElementById('token-address').textContent = '地址缺失（?token= 参数必填）';
      return;
    }
    document.getElementById('token-address').textContent = this.tokenAddress;

    // 外链
    const setHref = (id, url) => { const el = document.getElementById(id); if (el) el.href = url; };
    setHref('gmgn-token-btn', `https://gmgn.ai/bsc/token/${this.tokenAddress}`);
    setHref('bscscan-token-btn', `https://bscscan.com/token/${this.tokenAddress}`);
    setHref('fourmeme-btn', `https://four.meme/en/token/${this.tokenAddress}`);
    setHref('dexscreener-btn', `https://dexscreener.com/bsc/${this.tokenAddress}`);

    const copyBtn = document.getElementById('copy-token-btn');
    if (copyBtn) copyBtn.addEventListener('click', () => this._copyText(this.tokenAddress, copyBtn));
    document.getElementById('refresh-btn')?.addEventListener('click', () => location.reload());

    this._bindEvents();
    await this._waitForChartJS();

    // ⏱ URL 直达时间窗：先于首次取数就位（_loadChartData/_loadTableData 都读 this.tickWindowSec），
    // 并回填输入框——页面一打开就是窗口内视图，无需手敲
    if (this.urlWindowSec != null) {
      this.tickWindowSec = this.urlWindowSec;
      const input = document.getElementById('tick-time-window');
      if (input) input.value = String(this.urlWindowSec);
    }

    this._loadTokenInfo();
    // ⭐famous/🧠聪明钱/⚙️机器 名单先就位（图表标记依赖；memoized，失败=空集零标记
    // fail-open；必须在 _loadBpSets 之前——?bp= 直达路径内部会直接画图，晚到名单会漏标记）
    await Promise.all([this.ensureFamousRoster(), this.ensureSmartRoster(), this.ensureArbBotRoster()]);
    await this._loadBpSets();   // BP 点位先到（图叠画依赖 bpPoints 已就位）
    await Promise.all([this._loadChartData(), this._loadLifecycle()]);
    this._renderLifecycleForWindow();
    await this._loadTableData();
  }

  _bindEvents() {
    const $ = id => document.getElementById(id);
    $('apply-filters')?.addEventListener('click', () => this._applyFilters());
    $('prev-page')?.addEventListener('click', () => this._goToPage(this.currentPage - 1));
    $('next-page')?.addEventListener('click', () => this._goToPage(this.currentPage + 1));
    $('apply-tick-window')?.addEventListener('click', () => this._applyTickWindow());
    $('reset-tick-window')?.addEventListener('click', () => this._resetTickWindow());
    $('tick-time-window')?.addEventListener('keydown', e => { if (e.key === 'Enter') { e.preventDefault(); this._applyTickWindow(); } });
  }

  async _waitForChartJS() {
    let attempts = 0;
    while (typeof Chart === 'undefined' && attempts < 20) { await new Promise(r => setTimeout(r, 500)); attempts++; }
  }

  _copyText(text, btn) {
    navigator.clipboard.writeText(text).then(() => {
      const orig = btn.textContent; btn.textContent = '✓';
      setTimeout(() => { btn.textContent = orig; }, 1000);
    }).catch(() => {});
  }

  // ── token 信息（experiment_tokens 最近一条，无也不阻塞页面）──
  async _loadTokenInfo() {
    try {
      const resp = await fetch(`/api/token-ticks/info?token=${encodeURIComponent(this.tokenAddress)}`);
      const j = await resp.json();
      if (!j.success || !j.data) return;
      this.tokenInfo = j.data;
      const sym = this.tokenInfo.token_symbol || '-';
      const creator = this.tokenInfo.creator_address || '';
      const discovered = this.tokenInfo.discovered_at
        ? new Date(this.tokenInfo.discovered_at).toLocaleString('zh-CN') : '';
      const parts = [`<b class="text-white">${this._esc(sym)}</b>`];
      if (creator) {
        parts.push(`creator <a href="https://bscscan.com/address/${creator}" target="_blank" rel="noopener noreferrer" class="text-yellow-400 hover:underline font-mono text-xs" title="${this._esc(creator)}">${this._shortAddr(creator)}</a>`);
      }
      if (discovered) parts.push(`发现于 <span class="text-gray-300">${discovered}</span>`);
      const summary = document.getElementById('token-summary');
      if (summary) summary.innerHTML = parts.join(' · ');
    } catch (e) { /* 忽略：信息缺失不影响 ticks 浏览 */ }
  }

  // ── ⭐famous / 🧠聪明钱 名单标记（与 signals 页同源同口径）─────────
  // 名单缺席/失败=空集零标记 fail-open，不阻塞主图（signals 页同策略）。

  /** ⭐ 拉取 famous 钱包名单（memoized：页面生命周期内拉一次；失败也 memoize 成空 Set） */
  ensureFamousRoster() {
    if (this._famousWallets) return Promise.resolve(this._famousWallets);
    if (!this._famousRosterPromise) {
      this._famousRosterPromise = fetch('/api/rosters/famous-wallets')
        .then(r => (r.ok ? r.json() : null))
        .then(json => {
          const wallets = (json?.success && Array.isArray(json.data?.wallets)) ? json.data.wallets : [];
          this._famousWallets = new Set(wallets.map(w => String(w).toLowerCase()));
          this._famousProfiles = json?.data?.profiles || null;
          // T320 行为分组：名单 behavior / behaviorTaxonomy 两段 → 查询表（口径模块未加载、或名单没有这一段 = null）
          this._famousBehavior = FAMOUS_BEHAVIOR_INFO ? FAMOUS_BEHAVIOR_INFO.normalize(json?.data?.behavior, json?.data?.behaviorTaxonomy) : null;
          console.log(`⭐ famous 名单加载: ${this._famousWallets.size} 址 (v${json?.data?.version ?? '?'})`);
          return this._famousWallets;
        })
        .catch(err => {
          console.warn('⚠️ famous 名单加载失败，价格图将无 famous 标记:', err);
          this._famousWallets = new Set();
          return this._famousWallets;
        });
    }
    return this._famousRosterPromise;
  }

  /** 🧠 拉取聪明钱钱包名单（memoized；失败也 memoize 成空 Set） */
  ensureSmartRoster() {
    if (this._smartWallets) return Promise.resolve(this._smartWallets);
    if (!this._smartRosterPromise) {
      this._smartRosterPromise = fetch('/api/rosters/smart-money-wallets')
        .then(r => (r.ok ? r.json() : null))
        .then(json => {
          const wallets = (json?.success && Array.isArray(json.data?.wallets)) ? json.data.wallets : [];
          this._smartWallets = new Set(wallets.map(w => String(w).toLowerCase()));
          this._smartProfiles = json?.data?.profiles || null;
          console.log(`🧠 聪明钱名单加载: ${this._smartWallets.size} 址 (快照 ${json?.data?.meta?.snapshots ?? '?'})`);
          return this._smartWallets;
        })
        .catch(err => {
          console.warn('⚠️ 聪明钱名单加载失败，价格图将无聪明钱标记:', err);
          this._smartWallets = new Set();
          return this._smartWallets;
        });
    }
    return this._smartRosterPromise;
  }

  /** ⚙️ 拉取机器钱包名单（memoized；失败也 memoize 成空 Set——缺席不阻塞主图，仅零标记） */
  ensureArbBotRoster() {
    if (this._arbBotWallets) return Promise.resolve(this._arbBotWallets);
    if (!this._arbBotRosterPromise) {
      this._arbBotRosterPromise = fetch('/api/rosters/arb-bot-wallets')
        .then(r => (r.ok ? r.json() : null))
        .then(json => {
          const wallets = (json?.success && Array.isArray(json.data?.wallets)) ? json.data.wallets : [];
          this._arbBotWallets = new Set(wallets.map(w => String(w).toLowerCase()));
          this._arbBotProfiles = json?.data?.profiles || null;
          console.log(`⚙️ 机器钱包名单加载: ${this._arbBotWallets.size} 址 (GMGN 画像 arbBot 集)`);
          return this._arbBotWallets;
        })
        .catch(err => {
          console.warn('⚠️ 机器钱包名单加载失败，价格图将无机器标记:', err);
          this._arbBotWallets = new Set();
          return this._arbBotWallets;
        });
    }
    return this._arbBotRosterPromise;
  }

  /** ⭐ famous 钱包显示名：twitter_name（推特显示名）优先 → @twitter_username 回落 → GMGN name → null */
  _famousLabel(wallet) {
    const p = this._famousProfiles && this._famousProfiles[wallet];
    if (!p) return null;
    if (p.twitterName) return p.twitterName;
    if (p.twitterUsername) return `@${p.twitterUsername}`;
    if (p.name) return p.name;
    return null;
  }

  /**
   * ⭐ famous 钱包的行为分组中文名（T320：名单 behavior 段——极短收割 / 中短波段 / 长持 / 快进不清仓 /
   * 样本不足）；没分组 / 查询表未加载 / 口径模块未加载 → null（浮框不出分组行）
   */
  _famousGroup(wallet) {
    return FAMOUS_BEHAVIOR_INFO ? FAMOUS_BEHAVIOR_INFO.groupLabel(this._famousBehavior, wallet) : null;
  }

  /** 🧠 聪明钱钱包显示名：@twitter 优先 → name → null（null=tooltip 回落地址缩写） */
  _smartLabel(wallet) {
    const p = this._smartProfiles && this._smartProfiles[wallet];
    if (!p) return null;
    if (p.twitterUsername) return `@${p.twitterUsername}`;
    if (p.name) return p.name;
    return null;
  }

  /**
   * 名单钱包操作点位通用构建器（famous/聪明钱共用；气泡图气泡/K线图 scatter 双图表）：
   * wallet 口径 = sender_address || trader_address（与 FA/引擎、signals 页一致）；
   * 名单缺席=空数组；价格/金额门槛与主气泡同口径（MIN_BNB=0.005、price_bnb 有效）。
   * exclude=更高优先级名单地址集合（famous）——交集钱包行归高优先级标记防双计。
   */
  _buildRosterMarkPoints(tickData, wallets, kind, metaFn, exclude) {
    const buyPoints = [], sellPoints = [];
    if (!wallets || wallets.size === 0) return { buyPoints, sellPoints };
    const MIN_BNB = 0.005; // 与主气泡同口径（小额 tick 价格精度不足）
    for (const tick of tickData) {
      const wallet = (tick.sender_address || tick.trader_address || '').toLowerCase();
      if (!wallet || !wallets.has(wallet)) continue;
      if (exclude && exclude.size > 0 && exclude.has(wallet)) continue;
      const bnbAmount = parseFloat(tick.bnb_amount) || 0;
      if (bnbAmount < MIN_BNB) continue;
      const priceBnb = parseFloat(tick.price_bnb);
      if (!priceBnb || priceBnb <= 0) continue;
      const tradeType = tick.trade_type === 'buy' ? '买' : '卖';
      (tick.trade_type === 'buy' ? buyPoints : sellPoints).push({
        x: new Date(tick.block_time).getTime(),
        y: priceBnb,
        r: this._mapRadius(bnbAmount),
        [kind]: { wallet, bnb: bnbAmount, tradeType, ...metaFn(wallet) },
      });
    }
    return { buyPoints, sellPoints };
  }

  /** ⭐ famous 操作点位（金=买/紫=卖）：{x,y,r,_famous:{wallet,bnb,tradeType,label,group}}
   *  （group=该钱包的行为分组中文名〔T320〕；null=没分组 / 查询表未加载） */
  _buildFamousPoints(tickData) {
    return this._buildRosterMarkPoints(
      tickData, this._famousWallets, '_famous', (w) => ({ label: this._famousLabel(w), group: this._famousGroup(w) }));
  }

  /** 🧠 聪明钱操作点位（青=买/粉=卖）：famous 名单优先——交集钱包归 famous 防双计 */
  _buildSmartPoints(tickData) {
    return this._buildRosterMarkPoints(
      tickData, this._smartWallets, '_smart',
      (w) => {
        const p = this._smartProfiles && this._smartProfiles[w];
        return {
          label: this._smartLabel(w),
          tags: (p && Array.isArray(p.tags)) ? p.tags : [],
          hits: (p && Number(p.hits)) || 0,
          usd: (p && Number(p.usd)) || 0, // GMGN smartmoney 流出现次数/累计成交 USD（研究档案）
        };
      },
      this._famousWallets);
  }

  /** ⚙️ 机器钱包操作点位（橙=买/棕=卖）：优先级链尾——exclude = famous ∪ 聪明钱
   * （交集钱包行归上层人肉标记，机器标记只覆盖增量钱包）。stats=30d 画像 */
  _buildArbBotPoints(tickData) {
    const exclude = new Set([
      ...(this._famousWallets || []),
      ...(this._smartWallets || []),
    ]);
    return this._buildRosterMarkPoints(
      tickData, this._arbBotWallets, '_arbbot',
      (w) => {
        const p = this._arbBotProfiles && this._arbBotProfiles[w];
        return {
          tags: (p && Array.isArray(p.tags)) ? p.tags : [],
          stats: p || null, // 30d 画像：buyCount/sellCount/tokenNum/winrate/realizedProfitUsd
        };
      },
      exclude);
  }

  // ── BP 测试集点位（set JSON 本地文件；182 构建后 scp 回本地）──
  async _loadBpSets() {
    const sel = document.getElementById('bp-set-select');
    if (!sel) return;
    const sec = document.getElementById('bp-section');
    if (sec) sec.classList.add('hidden');
    sel.disabled = true;
    return;
    try {
      const resp = await fetch('/api/buy-point-sets');
      const j = await resp.json();
      const sets = (j.success && j.data) || [];
      sel.innerHTML = '<option value="">— 选择 BP 测试集 —</option>'
        + sets.map(s => `<option value="${this._esc(s.name)}">${this._esc(s.name)}（${s.points} 点位 / ${s.tokens} token${s.source ? ' / ' + s.source : ''}）</option>`).join('');
      sel.disabled = sets.length === 0;
      if (sets.length === 0) {
        document.getElementById('bp-section').classList.add('hidden');
        return;
      }
      document.getElementById('bp-section').classList.remove('hidden');
      sel.addEventListener('change', () => this._onBpSetChange());
      if (this.bpSetName && sets.some(s => s.name === this.bpSetName)) {
        sel.value = this.bpSetName;
        await this._loadBpPoints(this.bpSetName);
      }
    } catch (e) {
      console.warn('BP set 列表加载失败:', e);
      document.getElementById('bp-section').classList.add('hidden');
    }
  }

  async _onBpSetChange() {
    const sel = document.getElementById('bp-set-select');
    const name = sel ? sel.value : '';
    this.bpSetName = name;
    this._syncBpUrl();
    if (!name) { this.bpPoints = null; this.bpSignals = null; this.bpSetMeta = null; this._renderBpSection(); await this._loadChartData(); return; }
    await this._loadBpPoints(name);
  }

  _syncBpUrl() {
    const url = new URL(window.location);
    if (this.bpSetName) url.searchParams.set('bp', this.bpSetName); else url.searchParams.delete('bp');
    window.history.replaceState({}, '', url);
  }

  async _loadBpPoints(name) {
    this.bpSignals = null; // 信号触发点标记（含被拒腿；伴生 -signals.json 缺=无）
    try {
      const resp = await fetch(`/api/buy-point-set?set=${encodeURIComponent(name)}&token=${encodeURIComponent(this.tokenAddress)}`);
      const j = await resp.json();
      if (!j.success) throw new Error(j.error || `HTTP ${resp.status}`);
      const doc = j.data || {};
      this.bpPoints = doc.points || [];
      this.bpSignals = doc.signals || null;
      this.bpSetMeta = { name: doc.setName || name, builtAt: doc.builtAt, sampleRule: doc.sampleRule, counts: doc.counts };
    } catch (e) {
      console.warn('BP set 点位加载失败:', e);
      this.bpPoints = [];
      this.bpSetMeta = { name, error: e.message };
    }
    this._renderBpSection();
    await this._loadChartData(); // 重画图叠点位
  }

  _renderBpSection() {
    this._renderBpSignals();
    const tbody = document.getElementById('bp-table-body');
    const info = document.getElementById('bp-set-info');
    if (!tbody) return;
    if (!this.bpSetMeta) { tbody.innerHTML = ''; if (info) info.textContent = ''; return; }
    const pts = this.bpPoints || [];
    if (info) {
      const c = this.bpSetMeta.counts;
      info.textContent = this.bpSetMeta.error
        ? `加载失败: ${this.bpSetMeta.error}`
        : `本 token ${pts.length} 点位${c ? ` · 全集 ${c.points} 点位（${c.pointsBySource ? Object.entries(c.pointsBySource).map(([k, v]) => `${k} ${v}`).join(' + ') : ''}）` : ''}`;
    }
    if (!pts.length) {
      tbody.innerHTML = '<tr><td colspan="10" class="px-3 py-4 text-gray-500 text-center">本 token 无收录点位</td></tr>';
      return;
    }
    const fwdCell = (p, sec) => {
      const f = p.forwardReturns && p.forwardReturns.byHorizon && p.forwardReturns.byHorizon[sec];
      if (!f) return '<span class="text-gray-600">-</span>';
      const riseCls = f.maxRisePct >= 20 ? 'text-green-400' : f.maxRisePct >= 0 ? 'text-gray-200' : 'text-red-400';
      return `<span class="${riseCls}">${f.maxRisePct >= 0 ? '+' : ''}${f.maxRisePct.toFixed(1)}%/${f.lastPct >= 0 ? '+' : ''}${f.lastPct.toFixed(1)}%</span>`;
    };
    const epCell = (p) => {
      const ep = p.trade && p.trade.episode;
      if (!ep) return '<span class="text-gray-600">-</span>';
      const pnl = ep.pnlBnb;
      if (pnl == null) return `<span class="text-gray-400">${ep.open ? '持仓中' : 'pnl 缺'}</span>`;
      const cls = pnl >= 0 ? 'text-green-400' : 'text-red-400';
      return `<span class="${cls}">${pnl >= 0 ? '+' : ''}${pnl.toFixed(4)}</span>`;
    };
    tbody.innerHTML = pts.map(p => {
      const isLadder = p.source === 'ladder';
      const srcBadge = isLadder
        ? '<span class="px-2 py-0.5 text-xs rounded-full bg-purple-900 text-purple-300">ladder</span>'
        : p.source === 'signals'
          ? '<span class="px-2 py-0.5 text-xs rounded-full bg-cyan-900 text-cyan-300">signal</span>'
          : '<span class="px-2 py-0.5 text-xs rounded-full bg-orange-900 text-orange-300">trade</span>';
      const strat = isLadder
        ? `<span class="font-mono text-purple-300" title="${this._esc(p.ladder ? p.ladder.condition : '')}">${this._esc(p.signalInfo && p.signalInfo.strategyName || p.ladder && p.ladder.legId || '?')}</span>`
        : this._esc(p.signalInfo && p.signalInfo.strategyName || '-');
      const price = p.signalInfo && p.signalInfo.price;
      return `<tr class="hover:bg-gray-750 transition-colors">
        <td class="px-3 py-2 font-mono text-gray-300">${this._esc(p.pointId)}</td>
        <td class="px-3 py-2">${srcBadge}</td>
        <td class="px-3 py-2">${strat}</td>
        <td class="px-3 py-2 text-gray-300 whitespace-nowrap">${new Date(p.signalCreatedAt).toLocaleString('zh-CN')}</td>
        <td class="px-3 py-2 text-right font-mono text-gray-400">${p.anchorTickCount}${p.thin ? '<span class="text-yellow-500" title="锚<8 行 thin">·t</span>' : ''}${p.anchorZero ? '<span class="text-red-500" title="锚 0">·z</span>' : ''}</td>
        <td class="px-3 py-2 text-right font-mono text-gray-300">${price != null ? price.toExponential(2) : '-'}</td>
        <td class="px-3 py-2 text-right font-mono">${fwdCell(p, 60)}</td>
        <td class="px-3 py-2 text-right font-mono">${fwdCell(p, 300)}</td>
        <td class="px-3 py-2 text-right font-mono">${fwdCell(p, 900)}</td>
        <td class="px-3 py-2 text-right font-mono">${epCell(p)}</td>
      </tr>`;
    }).join('');
  }

  /** 信号触发点子表（含被拒腿；伴生 -signals.json 缺=整表隐藏） */
  _renderBpSignals() {
    const wrap = document.getElementById('bp-signals-wrap');
    const tbody = document.getElementById('bp-signals-body');
    if (!wrap || !tbody) return;
    const sigs = this.bpSignals || [];
    if (!sigs.length) { wrap.classList.add('hidden'); tbody.innerHTML = ''; return; }
    wrap.classList.remove('hidden');
    const pct = (v) => v == null ? '<span class="text-gray-600">-</span>'
      : `<span class="${v >= 20 ? 'text-green-400' : v >= 0 ? 'text-gray-200' : 'text-red-400'}">${v >= 0 ? '+' : ''}${v}%</span>`;
    const fwdCell = (s, sec) => {
      const f = s.fwd && s.fwd[String(sec)];
      if (!f || f.mx == null) return '<span class="text-gray-600">-</span>';
      return `<span class="font-mono">${pct(f.mx)} <span class="text-gray-500">/</span> ${pct(f.last)}</span>`;
    };
    const execBadge = (s) => {
      if (s.exec === 'executed') return '<span class="px-2 py-0.5 text-xs rounded-full bg-green-900 text-green-300">成交</span>';
      const r = s.reason || '';
      const cls = r.startsWith('bp_gate_') || r.startsWith('cheat_') ? 'bg-red-900 text-red-300' : 'bg-yellow-900 text-yellow-300';
      return `<span class="px-2 py-0.5 text-xs rounded-full ${cls}" title="${this._esc(r || s.exec || '')}">${this._esc(r || s.exec || '?')}</span>`;
    };
    tbody.innerHTML = sigs.map((s) => `<tr class="hover:bg-gray-750 transition-colors">
        <td class="px-3 py-2 font-mono text-cyan-300">${this._esc(s.leg || s.legId || '?')}${s.triggerNo != null ? `<span class="text-gray-500 text-xs">#${s.triggerNo}</span>` : ''}</td>
        <td class="px-3 py-2 text-gray-300 whitespace-nowrap">${new Date(s.at).toLocaleString('zh-CN')}</td>
        <td class="px-3 py-2 text-right font-mono text-cyan-300">${s.tickNo}<span class="text-gray-500">/${s.totalTicks}</span></td>
        <td class="px-3 py-2 text-right font-mono">${pct(s.vsFirstPct)}</td>
        <td class="px-3 py-2 text-right font-mono text-gray-300">${s.priceBnb != null ? s.priceBnb.toExponential(2) : '-'}</td>
        <td class="px-3 py-2 text-right font-mono">${fwdCell(s, 60)}</td>
        <td class="px-3 py-2 text-right font-mono">${fwdCell(s, 300)}</td>
        <td class="px-3 py-2 text-right font-mono">${fwdCell(s, 900)}</td>
        <td class="px-3 py-2">${execBadge(s)}</td>
      </tr>`).join('');
  }

  /** 点位叠画 dataset（scatter 三角/菱形；y=锚时刻最近 tick 的 price_bnb——BNB 轴对齐） */
  _bpScatterDatasets(tickData) {
    if (!this.bpPoints || !this.bpPoints.length) return [];
    // 时间窗（「只显示代币发出后 N 秒内的 ticks」）启用时窗外点位不叠画：
    // 与服务端 withinSeconds 同基=首个 tick 的 block_time；窗外点会把 time 轴拉宽、窗内 ticks 压扁
    const winEndMs = (this.tickWindowSec && this.firstTickTime != null)
      ? this.firstTickTime + this.tickWindowSec * 1000 : null;
    const trades = [], ladder = [], trig = [];
    for (const p of this.bpPoints) {
      const ts = new Date(p.signalCreatedAt).getTime();
      if (!Number.isFinite(ts)) continue;
      if (winEndMs != null && ts > winEndMs) continue; // 窗外点位——不展示
      const y = this._anchorPriceBnb(tickData, ts);
      if (y == null) continue; // 图窗内无价格行（点位在窗外）——不冒充
      const raw = { _bp: true, pointId: p.pointId, source: p.source, strategy: (p.signalInfo && p.signalInfo.strategyName) || (p.ladder && p.ladder.legId) || '-', anchor: p.anchorTickCount, fwd: p.forwardReturns, ladder: p.ladder };
      const pt = { x: ts, y, _bpRaw: raw };
      if (p.source === 'ladder') ladder.push(pt);
      else if (p.source === 'signals') trig.push(pt); // 信号源集=触发点位非成交点
      else trades.push(pt);
    }
    const mk = (data, color, pointStyle, label) => ({ type: 'scatter', label, data,
      pointStyle, pointRadius: 7, pointHoverRadius: 9, backgroundColor: color, borderColor: color, borderWidth: 1 });
    const out = [];
    // 信号触发点（含被拒腿）排最前=最上层：复审看的是触发位（成交点只晚几秒但口径不同）
    if (this.bpSignals && this.bpSignals.length) {
      const sigPts = [];
      for (const s of this.bpSignals) {
        const ts = new Date(s.at).getTime();
        if (!Number.isFinite(ts)) continue;
        if (winEndMs != null && ts > winEndMs) continue;
        const y = this._anchorPriceBnb(tickData, ts);
        if (y == null) continue;
        sigPts.push({ x: ts, y, _sigRaw: s });
      }
      if (sigPts.length) out.push({ type: 'scatter', label: `信号触发点 (${sigPts.length})`, data: sigPts,
        pointStyle: 'circle', pointRadius: 5, pointHoverRadius: 8,
        backgroundColor: 'rgba(34,211,238,0.95)', borderColor: 'rgba(8,145,178,1)', borderWidth: 1 });
    }
    if (trades.length) out.push(mk(trades, 'rgba(251,146,60,0.95)', 'triangle', `BP 成交买点 (${trades.length})`));
    if (ladder.length) out.push(mk(ladder, 'rgba(192,132,252,0.95)', 'rectRot', `BP ladder 挖掘 (${ladder.length})`));
    if (trig.length) out.push(mk(trig, 'rgba(34,211,238,0.95)', 'circle', `BP 触发点位 (${trig.length})`));
    return out;
  }

  /** 二分找 ≤ts 最近 tick 的 price_bnb（tickData block_time 升序） */
  _anchorPriceBnb(tickData, tsMs) {
    if (!tickData || !tickData.length) return null;
    let lo = 0, hi = tickData.length - 1, best = -1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      const t = new Date(tickData[mid].block_time).getTime();
      if (Number.isFinite(t) && t <= tsMs) { best = mid; lo = mid + 1; }
      else hi = mid - 1;
    }
    // best 起回扫最近的有效价（个别行 price_bnb 空）
    for (let i = best; i >= 0 && i > best - 20; i--) {
      const v = parseFloat(tickData[i].price_bnb);
      if (Number.isFinite(v) && v > 0) return v;
    }
    return null;
  }

  _bpTooltip(item) {
    const s = item.raw && item.raw._sigRaw;
    if (s) {
      const lines = [
        `🎯 信号触发 ${s.leg || s.legId || '?'} · tick#${s.tickNo}/${s.totalTicks}`,
        `时刻 ${new Date(s.at).toLocaleTimeString('zh-CN')}${s.vsFirstPct != null ? ` · vs 首笔 ${s.vsFirstPct >= 0 ? '+' : ''}${s.vsFirstPct}%` : ''}`,
        `结果 ${s.exec || '?'}${s.reason ? ` · ${s.reason}` : ''}`,
      ];
      if (s.fwd) {
        for (const sec of [60, 300, 900]) {
          const f = s.fwd[String(sec)];
          lines.push(`+${sec / 60}min: ${f && f.mx != null ? `${f.mx >= 0 ? '+' : ''}${f.mx}% 峰 / ${f.last >= 0 ? '+' : ''}${f.last}% 末` : 'null'}`);
        }
      }
      return lines;
    }
    const r = item.raw && item.raw._bpRaw;
    if (!r) return null;
    const lines = [`📍 ${r.pointId} [${r.source}] 策略:${r.strategy}`, `锚 ${r.anchor} ticks`];
    const fwd = r.fwd && r.fwd.byHorizon;
    if (fwd) {
      for (const sec of [60, 300, 900]) {
        const f = fwd[sec];
        lines.push(`+${sec / 60}min: ${f ? `${f.maxRisePct >= 0 ? '+' : ''}${f.maxRisePct}% 峰 / ${f.lastPct >= 0 ? '+' : ''}${f.lastPct}% 末` : 'null'}`);
      }
    }
    if (r.ladder && r.ladder.factors) {
      const f = r.ladder.factors;
      lines.push(`tradeCount=${f.tradeCount} buyVol=${f.buyVolumeBnb} holders=${f.holdersExDust}`);
    }
    return lines;
  }

  // ── 图表数据（全量窗口，limit 5000）─────────────────────────
  async _loadChartData() {
    try {
      const params = new URLSearchParams({ tokenAddress: this.tokenAddress, limit: '5000' });
      if (this.filters.tradeType !== 'all') params.set('tradeType', this.filters.tradeType);
      if (this.filters.from) params.set('from', this.filters.from);
      if (this.filters.to) params.set('to', this.filters.to);
      if (this.tickWindowSec) params.set('withinSeconds', String(this.tickWindowSec));

      const resp = await fetch(`/api/ticks?${params}`);
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const result = await resp.json();
      if (!result.success || !result.data?.length) {
        document.getElementById('chart-wrapper').style.display = 'none';
        document.getElementById('candle-chart-wrapper').style.display = 'none';
        const lcWrap = document.getElementById('lifecycle-chart-wrapper');
        if (lcWrap) lcWrap.classList.add('hidden');
        this._chartWindow = null;
        return;
      }
      document.getElementById('chart-wrapper').style.display = 'block';
      // reduce 而非 Math.min(...arr)：5000 条 spread 有栈溢出风险
      const firstTick = result.data.reduce((acc, t) => {
        const ms = new Date(t.block_time).getTime();
        if (!Number.isFinite(ms)) return acc;
        if (acc.time == null || ms < acc.time) acc.time = ms;
        if (acc.lastTime == null || ms > acc.lastTime) acc.lastTime = ms;
        if (t.block_number != null && (acc.block == null || t.block_number < acc.block)) acc.block = t.block_number;
        return acc;
      }, { time: null, lastTime: null, block: null });
      this.firstTickTime = firstTick.time;
      this.firstTickBlock = firstTick.block;
      // 生命周期图 X 轴跟随当前展示的 ticks 窗口（与气泡/K 线数据同源）
      this._chartWindow = (firstTick.time != null && firstTick.lastTime != null)
        ? { trimStart: firstTick.time, trimEnd: firstTick.lastTime, pinned: false }
        : null;
      this._initBubbleChart(result.data);
      this._initCandleChart(result.data);
      this._renderLifecycleForWindow();
    } catch (err) {
      console.error('加载图表数据失败:', err);
      document.getElementById('chart-wrapper').style.display = 'none';
      document.getElementById('candle-chart-wrapper').style.display = 'none';
      const lcWrap = document.getElementById('lifecycle-chart-wrapper');
      if (lcWrap) lcWrap.classList.add('hidden');
      this._chartWindow = null;
    }
  }

  /** 拉取代币生命周期分类段 + 动态 RSI（全局接口，与实验无关；run=该 token 所属最新 run） */
  async _loadLifecycle() {
    try {
      const params = new URLSearchParams({ token: this.tokenAddress });
      if (this.lifecycleExperimentId) params.set('experiment', this.lifecycleExperimentId);
      const response = await fetch(`/api/token-lifecycle?${params}`);
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const json = await response.json();
      this._lastLifecycle = (json?.success && json.data)
        ? json.data
        : { available: false, reason: 'fetch_failed', segments: [], rsiSeries: [] };
    } catch (error) {
      console.warn('获取生命周期分类失败:', error);
      this._lastLifecycle = { available: false, reason: 'fetch_failed', segments: [], rsiSeries: [] };
    }
  }

  // ── 表格数据（分页）─────────────────────────────────────────
  async _loadTableData() {
    try {
      const params = new URLSearchParams({
        tokenAddress: this.tokenAddress,
        limit: String(this.pageSize),
        offset: String((this.currentPage - 1) * this.pageSize),
      });
      if (this.filters.tradeType !== 'all') params.set('tradeType', this.filters.tradeType);
      if (this.filters.from) params.set('from', this.filters.from);
      if (this.filters.to) params.set('to', this.filters.to);
      if (this.tickWindowSec) params.set('withinSeconds', String(this.tickWindowSec));

      const resp = await fetch(`/api/ticks?${params}`);
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const result = await resp.json();
      const ticks = result.data || [];
      const pagination = result.pagination || {};
      this.totalTicks = pagination.total || 0;

      this._updateTickStats(ticks, this.totalTicks);
      this._renderTickTable(ticks);
      this._renderPagination();
    } catch (err) {
      console.error('加载表格数据失败:', err);
    }
  }

  // ── Bubble Chart ────────────────────────────────────────────
  _initBubbleChart(tickData) {
    const canvas = document.getElementById('tick-chart');
    if (!canvas) return;
    if (this.chart) { this.chart.destroy(); this.chart = null; }
    const ctx = canvas.getContext('2d');
    const buys = [], sells = [];
    const MIN_BNB = 0.005; // 小额 tick 价格精度不足（与信号页散点图同口径）
    // ⭐famous/🧠聪明钱/⚙️机器 操作点位（与 signals 页同款：独立气泡叠最顶层，
    // 主 buys/sells 剔除已标记行防双计——图例计数/悬停双气泡；优先级链
    // famous > 聪明钱 > 机器，交集钱包行归上层防双计）
    const famousMarks = this._buildFamousPoints(tickData);
    const smartMarks = this._buildSmartPoints(tickData);
    const arbbotMarks = this._buildArbBotPoints(tickData);
    const markedKeys = new Set([
      ...famousMarks.buyPoints, ...famousMarks.sellPoints,
      ...smartMarks.buyPoints, ...smartMarks.sellPoints,
      ...arbbotMarks.buyPoints, ...arbbotMarks.sellPoints,
    ].map(p => `${p.x}|${(p._famous || p._smart || p._arbbot).wallet}`));
    for (const tick of tickData) {
      const bnbAmount = parseFloat(tick.bnb_amount) || 0;
      if (bnbAmount < MIN_BNB) continue;
      const priceBnb = parseFloat(tick.price_bnb);
      if (!priceBnb || priceBnb <= 0) continue;
      const timestamp = new Date(tick.block_time).getTime();
      // famous/聪明钱行已进独立数据集，主数据集跳过
      const wallet = (tick.sender_address || tick.trader_address || '').toLowerCase();
      if (markedKeys.has(`${timestamp}|${wallet}`)) continue;
      const point = { x: timestamp, y: priceBnb, r: this._mapRadius(bnbAmount), _raw: tick };
      if (tick.trade_type === 'buy') buys.push(point); else sells.push(point);
    }
    // 🎯 钱包聚焦（与 signals 页同款）：气泡颜色走 scriptable——聚焦激活时非该钱包
    // 气泡统一灰淡、命中气泡原色加浓（alpha→1）；BP 点位（无钱包语义）保持原色不受影响。
    // 窗口切换重渲染后 scriptable 读 this._walletFocus 实时值，颜色自动跟随无需重建。
    const FOCUS_DIM_BG = 'rgba(148,163,184,0.10)';
    const FOCUS_DIM_BORDER = 'rgba(148,163,184,0.22)';
    const focusBg = (base, hi) => ctx => {
      if (!this._walletFocus) return base;
      const w = this._pointWallet(ctx.raw);
      return w == null ? base : (w === this._walletFocus ? hi : FOCUS_DIM_BG);
    };
    const focusBd = (base, hi) => ctx => {
      if (!this._walletFocus) return base;
      const w = this._pointWallet(ctx.raw);
      return w == null ? base : (w === this._walletFocus ? hi : FOCUS_DIM_BORDER);
    };

    this.chart = new Chart(ctx, {
      type: 'bubble',
      data: { datasets: [
        // ⭐famous 独立气泡（金=买/紫=卖）+ 🧠聪明钱独立气泡（青=买/粉=卖）+
        // ⚙️机器独立气泡（橙=买/棕=卖）：与 signals 页同款配色；Chart.js 倒序绘制
        // ——排最前=叠在普通气泡顶层（famous > 聪明钱 > 机器，交集钱包行归上层防双计）
        {
          label: `⭐Famous买 (${famousMarks.buyPoints.length})`,
          data: famousMarks.buyPoints,
          backgroundColor: focusBg('rgba(250,204,21,0.9)', 'rgba(250,204,21,1)'),
          borderColor: focusBd('#b45309', '#fbbf24'),
          borderWidth: 1.5,
        },
        {
          label: `⭐Famous卖 (${famousMarks.sellPoints.length})`,
          data: famousMarks.sellPoints,
          backgroundColor: focusBg('rgba(192,132,252,0.9)', 'rgba(192,132,252,1)'),
          borderColor: focusBd('#6b21a8', '#c084fc'),
          borderWidth: 1.5,
        },
        {
          label: `🧠聪明钱买 (${smartMarks.buyPoints.length})`,
          data: smartMarks.buyPoints,
          backgroundColor: focusBg('rgba(14,165,233,0.9)', 'rgba(14,165,233,1)'),
          borderColor: focusBd('#0c4a6e', '#38bdf8'),
          borderWidth: 1.5,
        },
        {
          label: `🧠聪明钱卖 (${smartMarks.sellPoints.length})`,
          data: smartMarks.sellPoints,
          backgroundColor: focusBg('rgba(244,114,182,0.9)', 'rgba(244,114,182,1)'),
          borderColor: focusBd('#831843', '#f472b6'),
          borderWidth: 1.5,
        },
        {
          label: `⚙️机器买 (${arbbotMarks.buyPoints.length})`,
          data: arbbotMarks.buyPoints,
          backgroundColor: focusBg('rgba(249,115,22,0.9)', 'rgba(249,115,22,1)'),
          borderColor: focusBd('#7c2d12', '#fb923c'),
          borderWidth: 1.5,
        },
        {
          label: `⚙️机器卖 (${arbbotMarks.sellPoints.length})`,
          data: arbbotMarks.sellPoints,
          backgroundColor: focusBg('rgba(180,83,9,0.9)', 'rgba(180,83,9,1)'),
          borderColor: focusBd('#fdba74', '#fdba74'),
          borderWidth: 1.5,
        },
        // BP 点位紧随名单标记之后、主气泡之前：倒序绘制下仍压在普通气泡上层
        // （排尾部会被几百个半透明气泡堆叠近似不透明地埋掉，实测橙三角零像素）
        ...this._bpScatterDatasets(tickData),
        { label: `Buy (${buys.length})`, data: buys, backgroundColor: focusBg('rgba(34,197,94,0.65)', 'rgba(34,197,94,0.95)'), borderColor: focusBd('rgba(22,163,74,0.9)', 'rgba(34,197,94,1)'), borderWidth: 1 },
        { label: `Sell (${sells.length})`, data: sells, backgroundColor: focusBg('rgba(239,68,68,0.65)', 'rgba(239,68,68,0.95)'), borderColor: focusBd('rgba(220,38,38,0.9)', 'rgba(248,113,113,1)'), borderWidth: 1 },
      ] },
      options: {
        responsive: true, maintainAspectRatio: false, animation: { duration: 400 },
        // 🎯 钱包聚焦：点击气泡=聚焦/取消该钱包（其它气泡灰淡）；点空白=取消；
        // 悬停气泡 cursor=pointer 提示可点。图例区点击走图例自身显隐逻辑，不触发。
        onClick: (evt, elements, chart) => this._handleBubbleClick(evt, elements, chart),
        onHover: (evt, elements) => {
          const target = evt.native && evt.native.target;
          if (target) target.style.cursor = (elements && elements.length) ? 'pointer' : 'default';
        },
        plugins: {
          legend: { display: true, position: 'top', labels: { boxWidth: 12, padding: 12 } },
          tooltip: { callbacks: {
            title(items) { return items.length ? new Date(items[0].raw.x).toLocaleString('zh-CN') : ''; },
            label: (item) => {
              // ⭐ famous 气泡：GMGN 用户名+钱包地址+金额（与 signals 页同款）
              if (item.raw._famous) {
                const f = item.raw._famous;
                const lines = [
                  `⭐Famous ${f.tradeType || ''} | ${f.bnb.toFixed(4)} BNB`,
                  `市值: ${(item.raw.y * 1e9).toFixed(2)} BNB`,
                ];
                if (f.label) lines.push(f.label);
                if (f.group) lines.push(`分组: ${f.group}`);
                lines.push(`钱包: ${f.wallet.slice(0, 8)}…${f.wallet.slice(-6)}`);
                return lines;
              }
              // 🧠 聪明钱气泡：twitter/标签+钱包地址+金额（GMGN smartmoney 流名单）
              if (item.raw._smart) {
                const f = item.raw._smart;
                const lines = [
                  `🧠聪明钱 ${f.tradeType || ''} | ${f.bnb.toFixed(4)} BNB`,
                  `市值: ${(item.raw.y * 1e9).toFixed(2)} BNB`,
                ];
                if (f.label) lines.push(f.label);
                if (f.tags && f.tags.length) lines.push(`标签: ${f.tags.join(',')}`);
                if (f.hits) lines.push(`GMGN流: ${f.hits} 次 / $${f.usd >= 1000 ? (f.usd / 1000).toFixed(1) + 'k' : f.usd.toFixed(0)}`);
                lines.push(`钱包: ${f.wallet.slice(0, 8)}…${f.wallet.slice(-6)}`);
                return lines;
              }
              // ⚙️ 机器钱包气泡：画像标签+30d 统计+钱包地址+金额（T198 arbBot 集）
              if (item.raw._arbbot) {
                const f = item.raw._arbbot;
                const lines = [
                  `⚙️机器钱包 ${f.tradeType || ''} | ${f.bnb.toFixed(4)} BNB`,
                  `市值: ${(item.raw.y * 1e9).toFixed(2)} BNB`,
                ];
                if (f.tags && f.tags.length) lines.push(`标签: ${f.tags.join(',')}`);
                const s = f.stats;
                if (s && (s.buyCount || s.sellCount)) {
                  const win = s.winrate != null ? `胜率${Math.round(s.winrate * 100)}%` : '';
                  const pnl = s.realizedProfitUsd != null
                    ? `已实现${s.realizedProfitUsd >= 0 ? '+' : '−'}$${Math.abs(s.realizedProfitUsd) >= 1000 ? (Math.abs(s.realizedProfitUsd) / 1000).toFixed(1) + 'k' : Math.abs(s.realizedProfitUsd).toFixed(0)}` : '';
                  lines.push(`30d: 买${s.buyCount}/卖${s.sellCount} · ${s.tokenNum}票 ${win ? '· ' + win : ''} ${pnl}`.trimEnd());
                }
                lines.push(`钱包: ${f.wallet.slice(0, 8)}…${f.wallet.slice(-6)}`);
                return lines;
              }
              const bp = this._bpTooltip(item);
              if (bp) return bp;
              const raw = item.raw._raw;
              const bnb = (parseFloat(raw.bnb_amount) || 0).toFixed(4);
              const price = parseFloat(raw.price_bnb || 0);
              // 钱包显示=发送者优先：sender_address（tx.from 真实 EOA）→ trader_address 回落
              const wallet = (raw.sender_address || raw.trader_address || '').slice(0, 8) + '...';
              return [`${raw.trade_type === 'buy' ? 'BUY' : 'SELL'} | ${bnb} BNB`, `市值: ${(price * 1e9).toFixed(2)} BNB`, `钱包: ${wallet}`];
            },
          } },
        },
        scales: {
          x: { type: 'time', time: { tooltipFormat: 'HH:mm:ss', displayFormats: { second: 'HH:mm:ss', minute: 'HH:mm' } }, ticks: { font: { size: 10 }, maxTicksLimit: 12 }, title: { display: true, text: '时间' } },
          y: { type: 'logarithmic', title: { display: true, text: '市值 (BNB)' }, ticks: { font: { size: 10 }, callback(v) { const m = v * 1e9; if (m >= 100) return m.toFixed(0); if (m >= 1) return m.toFixed(1); return m.toFixed(2); } } },
        },
      },
    });

    // 🎯 钱包聚焦：重渲染（时间窗/筛选切换）后数据集是新建对象——气泡缩放需重放，
    // 聚焦条统计也按新窗口重算（本页单 token，无 signals 页切票清除场景）
    this._applyWalletFocusScale(this.chart);
    this._refreshWalletFocusChip();
  }

  // ── 🎯 钱包聚焦（与 signals 页同款，仅气泡图；K 线 scatter 点无 r 不参与）──

  /** 点位 → 钱包地址（小写；无钱包语义返回 null）。口径 = sender||trader
   * （与 FA/名单标记构建器一致——解析失败回退 trader=聚合路由，点它=聚焦
   * 全部路由行，与绘制口径诚实一致）。BP 点位无钱包语义返回 null——点击
   * 不聚焦、聚焦不变灰。 */
  _pointWallet(pt) {
    if (!pt || typeof pt !== 'object') return null;
    if (pt._famous) return pt._famous.wallet || null;
    if (pt._smart) return pt._smart.wallet || null;
    if (pt._arbbot) return pt._arbbot.wallet || null;
    if (pt._raw) return (pt._raw.sender_address || pt._raw.trader_address || '').toLowerCase() || null;
    return null;
  }

  /** 点位 → {side:'buy'|'sell', bnb:number}（聚焦条统计用；非 tick 点返回 null） */
  _pointSideBnb(pt) {
    if (pt._famous || pt._smart || pt._arbbot) {
      const m = pt._famous || pt._smart || pt._arbbot;
      return { side: m.tradeType === '买' ? 'buy' : 'sell', bnb: Number(m.bnb) || 0 };
    }
    if (pt._raw) {
      return { side: pt._raw.trade_type === 'buy' ? 'buy' : 'sell', bnb: parseFloat(pt._raw.bnb_amount) || 0 };
    }
    return null;
  }

  /** 点击：气泡 → 聚焦/切换取消该钱包；空白 → 取消聚焦 */
  _handleBubbleClick(evt, elements, chart) {
    // 图例区点击走图例自身显隐逻辑，不当空白处理（防点击图例误清聚焦）
    const lg = chart.legend;
    if (lg && evt.x >= lg.left && evt.x <= lg.right && evt.y >= lg.top && evt.y <= lg.bottom) return;
    const el = elements && elements[0];
    if (!el) {
      if (this._walletFocus) this._clearWalletFocus();
      return;
    }
    const ds = chart.data.datasets[el.datasetIndex];
    const pt = ds && Array.isArray(ds.data) ? ds.data[el.index] : null;
    const w = this._pointWallet(pt);
    if (!w) return; // BP 点位等无钱包点位：不聚焦也不打断现有聚焦
    if (this._walletFocus === w) { this._clearWalletFocus(); return; }
    this._setWalletFocus(w);
  }

  _setWalletFocus(wallet) {
    this._walletFocus = wallet;
    this._applyWalletFocusScale(this.chart);
    if (this.chart) this.chart.update();
    this._refreshWalletFocusChip();
  }

  _clearWalletFocus() {
    if (!this._walletFocus) { this._refreshWalletFocusChip(); return; }
    this._walletFocus = null;
    this._applyWalletFocusScale(this.chart);
    if (this.chart) this.chart.update();
    this._refreshWalletFocusChip();
  }

  /** 聚焦气泡放大 1.4x（在灰淡背景上视觉跳出）；取消时还原。bubble 的 r 在点
   * 数据上（非 option），首次缩放前把原值记到 _rBase——窗口切换重建数据集后
   * 新点无 _rBase 自动补记，取消时精确还原。BP scatter 点 typeof r !== 'number'
   * 天然跳过。 */
  _applyWalletFocusScale(chart) {
    if (!chart) return;
    const on = !!this._walletFocus;
    for (const ds of (chart.data.datasets || [])) {
      if (!Array.isArray(ds.data)) continue;
      for (const pt of ds.data) {
        if (!pt || typeof pt !== 'object' || typeof pt.r !== 'number') continue;
        const w = this._pointWallet(pt);
        if (w == null) continue;
        if (pt._rBase == null) pt._rBase = pt.r;
        pt.r = (on && w === this._walletFocus)
          ? Math.max(pt._rBase * 1.4, pt._rBase + 2)
          : pt._rBase;
      }
    }
  }

  /** 聚焦信息条：钱包地址 + GMGN 跳转 + 买/卖笔数与 BNB + 净买 + 首末笔时刻——
   * 直接回答「这个钱包啥时候建仓、啥时候卖」。统计基于当前画出的点位（与用户
   * 所见同口径：famous/聪明钱/机器标记点已从主数据集剔重，不会双计）。 */
  _refreshWalletFocusChip() {
    const chip = document.getElementById('wallet-focus-chip');
    if (!chip) return;
    if (!this._walletFocus || !this.chart) {
      chip.classList.add('hidden');
      chip.innerHTML = '';
      return;
    }
    const stats = { buyN: 0, sellN: 0, buyBnb: 0, sellBnb: 0, firstMs: null, lastMs: null };
    for (const ds of (this.chart.data.datasets || [])) {
      if (!Array.isArray(ds.data)) continue;
      for (const pt of ds.data) {
        if (!pt || typeof pt !== 'object') continue;
        if (this._pointWallet(pt) !== this._walletFocus) continue;
        const sb = this._pointSideBnb(pt);
        if (!sb) continue;
        if (sb.side === 'buy') { stats.buyN++; stats.buyBnb += sb.bnb; }
        else { stats.sellN++; stats.sellBnb += sb.bnb; }
        if (stats.firstMs == null || pt.x < stats.firstMs) stats.firstMs = pt.x;
        if (stats.lastMs == null || pt.x > stats.lastMs) stats.lastMs = pt.x;
      }
    }
    const w = this._walletFocus;
    const net = stats.buyBnb - stats.sellBnb;
    const fmtT = ms => ms == null ? '-' : new Date(ms).toLocaleString('zh-CN', { hour12: false });
    chip.innerHTML = `
      <span>🎯</span>
      <span class="font-mono text-gray-100" title="${w}">${w.slice(0, 10)}…${w.slice(-8)}</span>
      <a href="https://gmgn.ai/bsc/address/${w}" target="_blank"
         class="text-blue-400 hover:text-blue-300 underline" title="GMGN 查看该钱包">GMGN ↗</a>
      <span class="text-green-400">买 ${stats.buyN} 笔 / ${stats.buyBnb.toFixed(3)} BNB</span>
      <span class="text-red-400">卖 ${stats.sellN} 笔 / ${stats.sellBnb.toFixed(3)} BNB</span>
      <span class="${net >= 0 ? 'text-green-400' : 'text-red-400'}">净买 ${net >= 0 ? '+' : '−'}${Math.abs(net).toFixed(3)} BNB</span>
      <span class="text-gray-400">首笔 ${fmtT(stats.firstMs)} · 末笔 ${fmtT(stats.lastMs)}</span>
      <button id="wallet-focus-clear" class="px-2 py-0.5 bg-gray-600 hover:bg-gray-500 rounded text-xs text-white">✕ 取消</button>
      <span class="text-xs text-gray-500">再点该钱包气泡或点空白处也可取消</span>`;
    chip.classList.remove('hidden');
    const clearBtn = document.getElementById('wallet-focus-clear');
    if (clearBtn) clearBtn.addEventListener('click', () => this._clearWalletFocus());
  }

  /** tick 气泡半径映射（BNB 交易额 → 3~15px，对数刻度；与信号页同口径） */
  _mapRadius(bnbAmount) {
    const logVal = Math.log10(Math.max(bnbAmount, 0.01));
    const normalized = Math.min(Math.max((logVal + 2) / 4, 0), 1); // 0.01 BNB ~ 100 BNB
    return 3 + normalized * (15 - 3);
  }

  // ── 区块 K 线（按 block_number 聚合 OHLC + 成交量副图）──────
  // 复用 _loadChartData 的窗口 ticks，在内存按 block_number 分组聚合 OHLC，
  // 与气泡图同源同口径（BSC 无 slot 概念，每根蜡烛=一个区块）。
  _buildBlockCandles(tickData) {
    if (this.firstTickBlock == null) return null;
    const map = new Map();   // blockNumber -> {t, open, high, low, close, buyVol, sellVol}
    for (const t of tickData) {
      if (t.block_number == null) continue;
      const price = parseFloat(t.price_bnb);
      if (!price || price <= 0) continue;
      const bnb = parseFloat(t.bnb_amount) || 0;
      const block = t.block_number;
      let g = map.get(block);
      if (!g) { g = { t: new Date(t.block_time).getTime(), open: price, high: price, low: price, close: price, buyVol: 0, sellVol: 0 }; map.set(block, g); }
      // 数据按 block_time 升序，首个=open；末个持续覆盖即 close
      g.high = Math.max(g.high, price);
      g.low = Math.min(g.low, price);
      g.close = price;
      if (t.trade_type === 'buy') g.buyVol += bnb; else g.sellVol += bnb;
    }
    if (!map.size) return null;
    const blocks = [...map.keys()].sort((a, b) => a - b);
    const ohlc = [], buyVol = [], sellVol = [];
    for (const block of blocks) {
      const g = map.get(block);
      const x = g.t;                                  // 区块首笔时间戳（financial parsing:false 要求每点自带数值 x）
      const blockSeq = block - this.firstTickBlock + 1; // 区块序号（tooltip 显示）
      ohlc.push({ x, o: g.open, h: g.high, l: g.low, c: g.close, blockSeq });
      buyVol.push({ x, y: g.buyVol, blockSeq });
      sellVol.push({ x, y: g.sellVol, blockSeq });
    }
    return { ohlc, buyVol, sellVol };
  }

  _initCandleChart(tickData) {
    const data = this._buildBlockCandles(tickData);
    const wrapper = document.getElementById('candle-chart-wrapper');
    if (!data) { if (wrapper) wrapper.style.display = 'none'; return; }
    if (wrapper) wrapper.style.display = 'block';
    if (this.candleChart) { this.candleChart.destroy(); this.candleChart = null; }
    if (this.volumeChart) { this.volumeChart.destroy(); this.volumeChart = null; }

    // 涨跌配色（与气泡图 buy绿/sell红 一致：close>=open 绿，否则红）
    const up = 'rgba(34,197,94,0.85)', down = 'rgba(239,68,68,0.85)';

    // 主图：candlestick（time x 轴 + 每根=一个区块；价格 logarithmic，与气泡图同轴类型）
    this.candleChart = new Chart(document.getElementById('candle-chart'), {
      type: 'candlestick',
      data: { datasets: [{ label: 'OHLC(BNB)', data: data.ohlc,
        backgroundColors: { up, down, unchanged: up }, borderColors: { up, down, unchanged: up } }] },
      options: {
        responsive: true, maintainAspectRatio: false, animation: { duration: 400 },
        plugins: {
          legend: { labels: { boxWidth: 12, padding: 12 } },
          tooltip: { callbacks: {
            title: items => {
              if (!items.length) return '';
              const r = items[0].raw;
              // 名单/BP 点位无 blockSeq——回落纯时刻（不冒充区块序号）
              return r.blockSeq != null
                ? `区块序号 ${r.blockSeq} · ${new Date(r.x).toLocaleTimeString('zh-CN')}`
                : new Date(r.x).toLocaleTimeString('zh-CN');
            },
            label: it => {
              // ⭐famous 点位：GMGN 用户名+钱包地址+金额（与散点图同款）
              if (it.raw._famous) {
                const f = it.raw._famous;
                const lines = [
                  `⭐Famous ${f.tradeType || ''} | ${f.bnb.toFixed(4)} BNB`,
                  `市值: ${(it.raw.y * 1e9).toFixed(2)} BNB`,
                ];
                if (f.label) lines.push(f.label);
                if (f.group) lines.push(`分组: ${f.group}`);
                lines.push(`钱包: ${f.wallet.slice(0, 8)}…${f.wallet.slice(-6)}`);
                return lines;
              }
              // 🧠 聪明钱点位：twitter/标签+钱包地址+金额（与散点图同款）
              if (it.raw._smart) {
                const f = it.raw._smart;
                const lines = [
                  `🧠聪明钱 ${f.tradeType || ''} | ${f.bnb.toFixed(4)} BNB`,
                  `市值: ${(it.raw.y * 1e9).toFixed(2)} BNB`,
                ];
                if (f.label) lines.push(f.label);
                if (f.tags && f.tags.length) lines.push(`标签: ${f.tags.join(',')}`);
                if (f.hits) lines.push(`GMGN流: ${f.hits} 次 / $${f.usd >= 1000 ? (f.usd / 1000).toFixed(1) + 'k' : f.usd.toFixed(0)}`);
                lines.push(`钱包: ${f.wallet.slice(0, 8)}…${f.wallet.slice(-6)}`);
                return lines;
              }
              // ⚙️ 机器钱包点位：画像标签+30d 统计+钱包地址+金额（与散点图同款）
              if (it.raw._arbbot) {
                const f = it.raw._arbbot;
                const lines = [
                  `⚙️机器钱包 ${f.tradeType || ''} | ${f.bnb.toFixed(4)} BNB`,
                  `市值: ${(it.raw.y * 1e9).toFixed(2)} BNB`,
                ];
                if (f.tags && f.tags.length) lines.push(`标签: ${f.tags.join(',')}`);
                const s = f.stats;
                if (s && (s.buyCount || s.sellCount)) {
                  const win = s.winrate != null ? `胜率${Math.round(s.winrate * 100)}%` : '';
                  const pnl = s.realizedProfitUsd != null
                    ? `已实现${s.realizedProfitUsd >= 0 ? '+' : '−'}$${Math.abs(s.realizedProfitUsd) >= 1000 ? (Math.abs(s.realizedProfitUsd) / 1000).toFixed(1) + 'k' : Math.abs(s.realizedProfitUsd).toFixed(0)}` : '';
                  lines.push(`30d: 买${s.buyCount}/卖${s.sellCount} · ${s.tokenNum}票 ${win ? '· ' + win : ''} ${pnl}`.trimEnd());
                }
                lines.push(`钱包: ${f.wallet.slice(0, 8)}…${f.wallet.slice(-6)}`);
                return lines;
              }
              // BP 点位（此前落 OHLC 分支打 $undefined——路由到专属 tooltip）
              const bp = this._bpTooltip(it);
              if (bp) return bp;
              const p = it.raw, dir = p.c >= p.o ? '▲' : '▼';
              return [`${dir} O ${(p.o * 1e9).toFixed(2)}  H ${(p.h * 1e9).toFixed(2)}`, `   L ${(p.l * 1e9).toFixed(2)}  C ${(p.c * 1e9).toFixed(2)} BNB`];
            },
          } },
        },
        scales: {
          x: { type: 'time', time: { tooltipFormat: 'HH:mm:ss', displayFormats: { second: 'HH:mm:ss', minute: 'HH:mm' } },
               // candlestick 控制器泄漏 ticks.source:'data'/major/autoSkipPadding:75（刻度=数据点时间戳，跳选后轴末端整段无刻度）→ 恢复 time 轴默认整刻度
               ticks: { font: { size: 10 }, maxTicksLimit: 12, source: 'auto', major: { enabled: false }, autoSkipPadding: 3 },
               title: { display: true, text: '时间' } },
          y: { type: 'logarithmic', title: { display: true, text: '市值 (BNB)' },
               ticks: { font: { size: 10 }, callback(v) { const m = v * 1e9; if (m >= 100) return m.toFixed(0); if (m >= 1) return m.toFixed(1); return m.toFixed(2); } } },
        },
      },
    });

    // ⭐famous/🧠聪明钱/⚙️机器 + BP 点位叠画（candlestick 控制器 mixed scatter 兼容性未知——
    // 失败只 warn 不伤 K 线本体；三角 scatter 与 signals 页 K 线同款配色，famous > 聪明钱 >
    // 机器优先级链防双计）
    try {
      const famousMarks = this._buildFamousPoints(tickData);
      const smartMarks = this._buildSmartPoints(tickData);
      const arbbotMarks = this._buildArbBotPoints(tickData);
      const rosterDs = [
        { label: `⭐Famous买 (${famousMarks.buyPoints.length})`, data: famousMarks.buyPoints, type: 'scatter',
          pointStyle: 'triangle', pointRadius: 8, pointHoverRadius: 10,
          backgroundColor: 'rgba(250,204,21,0.95)', borderColor: '#b45309', borderWidth: 1.5 },
        { label: `⭐Famous卖 (${famousMarks.sellPoints.length})`, data: famousMarks.sellPoints, type: 'scatter',
          pointStyle: 'triangle', rotation: 180, pointRadius: 8, pointHoverRadius: 10,
          backgroundColor: 'rgba(192,132,252,0.95)', borderColor: '#6b21a8', borderWidth: 1.5 },
        { label: `🧠聪明钱买 (${smartMarks.buyPoints.length})`, data: smartMarks.buyPoints, type: 'scatter',
          pointStyle: 'triangle', pointRadius: 8, pointHoverRadius: 10,
          backgroundColor: 'rgba(14,165,233,0.95)', borderColor: '#0c4a6e', borderWidth: 1.5 },
        { label: `🧠聪明钱卖 (${smartMarks.sellPoints.length})`, data: smartMarks.sellPoints, type: 'scatter',
          pointStyle: 'triangle', rotation: 180, pointRadius: 8, pointHoverRadius: 10,
          backgroundColor: 'rgba(244,114,182,0.95)', borderColor: '#831843', borderWidth: 1.5 },
        { label: `⚙️机器买 (${arbbotMarks.buyPoints.length})`, data: arbbotMarks.buyPoints, type: 'scatter',
          pointStyle: 'triangle', pointRadius: 8, pointHoverRadius: 10,
          backgroundColor: 'rgba(249,115,22,0.95)', borderColor: '#7c2d12', borderWidth: 1.5 },
        { label: `⚙️机器卖 (${arbbotMarks.sellPoints.length})`, data: arbbotMarks.sellPoints, type: 'scatter',
          pointStyle: 'triangle', rotation: 180, pointRadius: 8, pointHoverRadius: 10,
          backgroundColor: 'rgba(180,83,9,0.95)', borderColor: '#fdba74', borderWidth: 1.5 },
      ];
      const bpDs = this._bpScatterDatasets(tickData);
      const overlay = [...rosterDs, ...bpDs];
      // unshift 排最前：倒序绘制=排前者画在上层（与气泡图同修，密集蜡烛区不再压点）
      overlay.forEach(d => { d.parsing = { xAxisKey: 'x', yAxisKey: 'y' }; });
      this.candleChart.data.datasets.unshift(...overlay);
      this.candleChart.update();
    } catch (e) { console.warn('K 线标记叠画失败（气泡图仍有点位）:', e); }

    // 副图：成交量 bar（buy 绿 / sell 红 堆叠；time x 轴与主图对齐）
    this.volumeChart = new Chart(document.getElementById('volume-chart'), {
      type: 'bar',
      data: { datasets: [
        { label: `Buy (${data.buyVol.reduce((s, p) => s + p.y, 0).toFixed(2)} BNB)`, data: data.buyVol, backgroundColor: 'rgba(34,197,94,0.6)', stack: 'vol' },
        { label: `Sell (${data.sellVol.reduce((s, p) => s + p.y, 0).toFixed(2)} BNB)`, data: data.sellVol, backgroundColor: 'rgba(239,68,68,0.6)', stack: 'vol' },
      ] },
      options: {
        responsive: true, maintainAspectRatio: false, animation: { duration: 400 },
        plugins: {
          legend: { labels: { boxWidth: 12, padding: 12 } },
          tooltip: { callbacks: {
            title: items => items.length ? `区块序号 ${items[0].raw.blockSeq} · ${new Date(items[0].raw.x).toLocaleTimeString('zh-CN')}` : '',
            label: it => `${it.dataset.label.split(' ')[0]} ${(it.raw.y).toFixed(4)} BNB`,
          } },
        },
        scales: {
          x: { type: 'time', stacked: true, time: { displayFormats: { second: 'HH:mm:ss', minute: 'HH:mm' } },
               ticks: { font: { size: 10 }, maxTicksLimit: 12 }, grid: { display: false } },
          y: { stacked: true, title: { display: true, text: 'Vol (BNB)' }, ticks: { font: { size: 10 } } },
        },
      },
    });
  }

  // ── 交易明细表格 ────────────────────────────────────────────
  _renderTickTable(ticks) {
    const tbody = document.getElementById('tick-table-body');
    const offset = (this.currentPage - 1) * this.pageSize;
    tbody.innerHTML = ticks.map((tick, i) => {
      const idx = offset + i + 1;
      const time = new Date(tick.block_time).toLocaleString('zh-CN');
      const isBuy = tick.trade_type === 'buy';
      const typeBadge = isBuy
        ? '<span class="px-2 py-0.5 text-xs rounded-full bg-green-900 text-green-300">Buy</span>'
        : '<span class="px-2 py-0.5 text-xs rounded-full bg-red-900 text-red-300">Sell</span>';
      let phaseBadge = '';
      if (this.firstTickTime) {
        const elapsed = Math.floor((new Date(tick.block_time).getTime() - this.firstTickTime) / 1000);
        phaseBadge = `<span class="px-2 py-0.5 text-xs rounded-full bg-gray-700 text-gray-300">${elapsed}s</span>`;
      }
      const price = parseFloat(tick.price_bnb || 0);
      const priceStr = price > 0 ? price.toExponential(3) : '-';
      const bnbStr = this._fmtBnb(parseFloat(tick.bnb_amount || 0));
      const tokenAmount = tick.token_amount != null ? this._formatNum(parseFloat(tick.token_amount)) : '-';
      // 钱包列=发送者优先：sender_address（tx.from 真实 EOA）→ trader_address 回落
      // （trader 恒=flap 事件 msg.sender，经聚合路由的行是路由地址非钱包本人）
      const wallet = (tick.sender_address || tick.trader_address || '').toLowerCase();
      const isCreator = this.tokenInfo?.creator_address && wallet === String(this.tokenInfo.creator_address).toLowerCase();
      const creatorBadge = isCreator ? '<span class="ml-1 px-1.5 py-0.5 text-[10px] rounded bg-violet-900 text-violet-300 font-sans">creator</span>' : '';
      // 钱包链接指向站内 /trader/:address 行为/画像页（同 pumpfun 母版 /token/:address 模式），
      // bscscan 降为辅助外链小图标
      const trader = wallet
        ? `<span class="inline-flex items-center"><a href="/trader/${wallet}" target="_blank" rel="noopener noreferrer" class="text-blue-400 hover:text-blue-300 font-mono" title="钱包统计/行为页：${this._esc(wallet)}">${wallet.slice(0, 8)}...</a>${creatorBadge}<a href="https://bscscan.com/address/${wallet}" target="_blank" rel="noopener noreferrer" class="ml-0.5 text-gray-500 hover:text-blue-400 text-[10px]" title="BscScan">B</a></span>`
        : '-';
      const tx = tick.tx_hash
        ? `<a href="https://bscscan.com/tx/${tick.tx_hash}" target="_blank" rel="noopener noreferrer" class="text-blue-400 hover:text-blue-300 font-mono" title="${this._esc(tick.tx_hash)}">${tick.tx_hash.slice(0, 10)}...</a>`
        : '-';
      const block = tick.block_number != null
        ? `<a href="https://bscscan.com/block/${tick.block_number}" target="_blank" rel="noopener noreferrer" class="text-blue-400 hover:text-blue-300 font-mono">${tick.block_number}</a>`
        : '-';
      const blockElapsed = (tick.block_number != null && this.firstTickBlock != null) ? (tick.block_number - this.firstTickBlock + 1) : '-';
      return `<tr class="hover:bg-gray-750 transition-colors">
        <td class="px-4 py-2 text-gray-500">${idx}</td>
        <td class="px-4 py-2 text-gray-300 whitespace-nowrap">${time}</td>
        <td class="px-4 py-2 text-right font-mono text-gray-400">${block}</td>
        <td class="px-4 py-2 text-right font-mono text-gray-400">${blockElapsed}</td>
        <td class="px-4 py-2">${typeBadge}</td>
        <td class="px-4 py-2 whitespace-nowrap">${phaseBadge}</td>
        <td class="px-4 py-2 text-right font-mono text-gray-200">${priceStr}</td>
        <td class="px-4 py-2 text-right font-mono text-gray-200">${bnbStr}</td>
        <td class="px-4 py-2 text-right font-mono text-gray-200">${tokenAmount}</td>
        <td class="px-4 py-2">${trader}</td>
        <td class="px-4 py-2">${tx}</td>
      </tr>`;
    }).join('');
  }

  _renderPagination() {
    const totalPages = Math.max(1, Math.ceil(this.totalTicks / this.pageSize));
    const start = (this.currentPage - 1) * this.pageSize + 1;
    const end = Math.min(this.currentPage * this.pageSize, this.totalTicks);
    document.getElementById('page-info').textContent = `第 ${this.currentPage} / ${totalPages} 页 ｜ 显示 ${start}-${end} / 共 ${this.totalTicks} 条`;
    document.getElementById('tick-table-info').textContent = `共 ${this.totalTicks} 条`;
    document.getElementById('prev-page').disabled = this.currentPage <= 1;
    document.getElementById('next-page').disabled = this.currentPage >= totalPages;
  }

  _updateTickStats(ticks, total) {
    const buys = ticks.filter(t => t.trade_type === 'buy').length;
    const sells = ticks.filter(t => t.trade_type === 'sell').length;
    const bnbVolume = ticks.reduce((sum, t) => sum + parseFloat(t.bnb_amount || 0), 0);
    document.getElementById('stat-total').textContent = total.toLocaleString();
    document.getElementById('stat-buys').textContent = buys.toLocaleString();
    document.getElementById('stat-sells').textContent = sells.toLocaleString();
    document.getElementById('stat-volume').textContent = bnbVolume.toFixed(2) + ' BNB';
  }

  // ── 分页 / 筛选 ─────────────────────────────────────────────
  async _goToPage(page) {
    const totalPages = Math.max(1, Math.ceil(this.totalTicks / this.pageSize));
    if (page < 1 || page > totalPages) return;
    this.currentPage = page;
    await this._loadTableData();
    document.getElementById('tick-table-body')?.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  async _applyFilters() {
    this.filters.tradeType = document.getElementById('filter-type').value;
    this.filters.from = document.getElementById('filter-from').value || '';
    this.filters.to = document.getElementById('filter-to').value || '';
    this.currentPage = 1;
    await Promise.all([this._loadChartData(), this._loadTableData()]);
  }

  async _applyTickWindow() {
    const input = document.getElementById('tick-time-window');
    if (!input) return;
    const raw = input.value.trim();
    const val = Number(raw);
    this.tickWindowSec = (raw !== '' && Number.isFinite(val) && val > 0) ? val : null;
    this.currentPage = 1;
    await Promise.all([this._loadChartData(), this._loadTableData()]);
  }

  async _resetTickWindow() {
    const input = document.getElementById('tick-time-window');
    if (input) input.value = '';
    this.tickWindowSec = null;
    this.currentPage = 1;
    await Promise.all([this._loadChartData(), this._loadTableData()]);
  }

  _lifecycleColors() {
    // 深色卡片表面（bg-gray-800=#1f2937）上按全对校验选出的类别色：
    // dataviz validate_palette --mode dark --surface #1f2937 --pairs all 全部通过
    // （CVD ΔE >= 11.2、常视 ΔE >= 15.6、对表面 >= 3:1）。生产四类家族
    // mm/heat/cold/zhuang 任意两段相邻都可分；other（未分类）用中性灰+斜纹，
    // 不占分类色相；holder/steady 为旧版家族留档色。只按家族固定取色，
    // 同一家族永不因出现顺序或筛选而换色。颜色不单独承担类别识别：段内有文字、
    // 图例和段表给出完整名称。
    return {
      mm: '#2773ee',
      heat: '#f3680f',
      cold: '#3bb693',
      zhuang: '#c13b9f',
      holder: '#8c99dd',
      steady: '#a75c51',
      other: '#64748b',
    };
  }

  _lifecycleColor(family) {
    const colors = this._lifecycleColors();
    const fixed = {
      mm: 'mm', market_maker: 'mm', market_maker_regular: 'mm', strong_mm: 'mm',
      market_maker_early: 'mm', market_maker_late: 'mm', suspected_market_maker: 'mm',
      heat: 'heat', hot: 'heat', high_heat: 'heat',
      cold: 'cold', quiet: 'cold', low_activity: 'cold',
      zhuang: 'zhuang', weak_zhuang: 'zhuang',
      holder: 'holder', high_hold: 'holder', famous: 'holder',
      steady: 'steady', trend: 'steady',
      other: 'other',
    };
    if (!family) return '#94a3b8';
    if (Object.prototype.hasOwnProperty.call(fixed, family)) return colors[fixed[family]];
    const extras = [colors.mm, colors.heat, colors.cold, colors.zhuang, colors.holder, colors.steady];
    let h = 0;
    for (let i = 0; i < String(family).length; i++) h = (h * 31 + String(family)[i].charCodeAt(i)) >>> 0;
    return extras[h % extras.length];
  }

  _lifecycleInk(family) {
    // 色带内文字墨色：浅青(cold)/亮橙(heat)/浅紫(holder) 深墨（WCAG >= 6），
    // 蓝/zhuang/steady/other 白字（APCA >= 71）。文字始终是文本色，不穿类别色。
    const dark = {
      cold: 1, quiet: 1, low_activity: 1,
      heat: 1, hot: 1, high_heat: 1,
      holder: 1, high_hold: 1, famous: 1,
    };
    return dark[family] ? '#0b1220' : '#f8fafc';
  }

  /**
   * 代币生命周期类别带：X 轴与当前展示窗口一致（共享 _chartWindow），不重新计算窗口。
   * 没有分类 run 时显示明确空态，不画假色带。
   */
  _lifecycleRsiColor(pt) {
    if (pt && pt.family) return this._lifecycleColor(pt.family);
    return '#94a3b8';
  }

  /**
   * 代币生命周期图与主气泡图水平对齐：把主图左侧 Y 轴占宽（chartArea.left）与右侧留白
   * 补到生命周期图外框内边距上（两图 canvas 同宽同基准 padding=20），使两图 X 轴绘图区
   * 落在同一像素区间。
   */
  _alignLifecyclePadToMain(mainChart) {
    const pad = document.getElementById('lifecycle-chart-pad');
    if (!pad) return;
    const base = 20; // 模板内联左右 padding（与 .chart-container 一致）
    const area = mainChart && mainChart.chartArea;
    if (area && Number.isFinite(mainChart.width)) {
      pad.style.paddingLeft = `${base + Math.max(0, area.left)}px`;
      pad.style.paddingRight = `${base + Math.max(0, mainChart.width - area.right)}px`;
    } else {
      pad.style.paddingLeft = `${base}px`;
      pad.style.paddingRight = `${base}px`;
    }
  }

  /** 窗口尺寸变化后主图 chartArea / x 轴范围重算 → 防抖重绘生命周期图重对齐（只绑一次） */
  _bindLifecycleResizeSync() {
    if (this._lifecycleResizeBound) return;
    this._lifecycleResizeBound = true;
    let timer = null;
    window.addEventListener('resize', () => {
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => {
        timer = null;
        if (this._lastLifecycle) this._renderLifecycleForWindow();
      }, 150);
    });
  }

  _patternPointColor(p) {
    const pt = (p && p.patternType) || {};
    if (typeof pt.color === 'string' && pt.color) return pt.color;
    const def = (this._lifecyclePatternTypes || []).concat(this._lifecycleSellPatternTypes || []).find(x => x && x.id === pt.id);
    return (def && def.color) || '#94a3b8';
  }

  /**
   * 代币生命周期类别与核心指标：类别色带 + 动态生命周期 RSI 折线
   * （与信号页同款；折线按点位所处生命周期类别着色；X 轴跟随当前展示的 ticks 窗口）。
   * 没有分类 run 时仍可只画 RSI（无类别色带、折线灰色），不伪造类别。
   */
  _renderLifecycleForWindow() {
    if (this._lastLifecycle === null) return;
    const wrapper = document.getElementById('lifecycle-chart-wrapper');
    if (!wrapper) return;
    wrapper.classList.remove('hidden');
    const canvas = document.getElementById('lifecycle-chart');
    const empty = document.getElementById('lifecycle-empty');
    const tooltip = document.getElementById('lifecycle-tooltip');
    const legend = document.getElementById('lifecycle-legend');
    const versionEl = document.getElementById('lifecycle-version');
    const tbody = document.getElementById('lifecycle-table-body');
    const data = this._lastLifecycle;
    const rawSegs = (data && data.available && Array.isArray(data.segments)) ? data.segments : [];
    const rsiSeriesRaw = (data && Array.isArray(data.rsiSeries)) ? data.rsiSeries : [];
    const rsiSeries = rsiSeriesRaw
      .filter(p => p && Number.isFinite(p.t) && (Number.isFinite(p.rsiLife) || Number.isFinite(p.rsiBlock2)))
      .sort((a, b) => a.t - b.t);
    const hasSegments = rawSegs.length > 0;
    const patternTypes = (data && Array.isArray(data.patternTypes)) ? data.patternTypes : [];
    const patternPointsRaw = (data && Array.isArray(data.patternPoints)) ? data.patternPoints : [];
    const patternEvalRaw = (data && Array.isArray(data.patternEvalPoints)) ? data.patternEvalPoints : [];
    const sellPatternTypes = (data && Array.isArray(data.sellPatternTypes)) ? data.sellPatternTypes : [];
    const sellPatternPointsRaw = (data && Array.isArray(data.sellPatternPoints)) ? data.sellPatternPoints : [];
    const sellPatternEvalRaw = (data && Array.isArray(data.sellPatternEvalPoints)) ? data.sellPatternEvalPoints : [];
    const destroyChart = () => {
      if (this.lifecycleChart) { try { this.lifecycleChart.destroy(); } catch (_e) { /* noop */ } this.lifecycleChart = null; }
      this._lifecycleSegments = [];
      this._lifecycleRsiSeries = [];
      this._lifecycleHoverTime = null;
      this._lifecyclePatternTypes = [];
      this._lifecyclePatternPoints = [];
      this._lifecyclePatternEvalAll = [];
      this._lifecyclePatternEvalPoints = [];
      this._lifecycleSellPatternTypes = [];
      this._lifecycleSellPatternPoints = [];
      this._lifecycleSellPatternEvalAll = [];
      this._lifecycleSellPatternEvalPoints = [];
    };
    const showEmpty = (msg) => {
      destroyChart();
      canvas.style.display = 'none';
      empty.textContent = msg;
      empty.classList.remove('hidden');
      empty.style.display = 'flex';
      legend.textContent = '';
      if (tooltip) tooltip.classList.add('hidden');
      tbody.textContent = '';
      const _ptb = document.getElementById('pattern-table-body');
      if (_ptb) _ptb.textContent = '';
      const _peb = document.getElementById('pattern-eval-table-body');
      if (_peb) _peb.textContent = '';
      versionEl.textContent = '';
    };

    if (!hasSegments && rsiSeries.length === 0) {
      const reason = data && data.reason === 'no_run'
        ? '该代币尚无生命周期分类数据（且暂无可算 RSI 的可靠价格 tick）'
        : '暂无代币生命周期分类与 RSI 数据';
      showEmpty(reason);
      return;
    }

    const win = this._chartWindow;
    // 共享展示窗口口径（与散点图/K线/Holder 一致）：数据窗口=trimStart..trimEnd；
    // 时间标注窗=annStart..annEnd；非钉轴时 X 轴范围再并入标注时刻（信号可能落在末笔 tick 之后）。
    const sigLo = win ? (win.annStart != null ? win.annStart : win.trimStart) : null;
    const sigHi = win ? (win.annEnd != null ? win.annEnd : win.trimEnd) : null;
    const segTimes = hasSegments
      ? rawSegs.flatMap(s => [s.startTime, s.endTime ?? s.startTime]).filter(Number.isFinite)
      : [];
    const rsiTimes = rsiSeries.map(p => p.t).filter(Number.isFinite);
    const allTimes = segTimes.length ? segTimes : rsiTimes;
    const segMin = allTimes.length ? Math.min(...allTimes) : NaN;
    const segMax = allTimes.length ? Math.max(...allTimes) : NaN;
    let trimStart = win ? win.trimStart : segMin;
    let trimEnd = win ? win.trimEnd : segMax;
    if (!(Number.isFinite(trimStart) && Number.isFinite(trimEnd)) || trimEnd <= trimStart) {
      trimEnd = Number.isFinite(trimStart) ? trimStart + 60000 : NaN;
    }
    if (!(Number.isFinite(trimStart) && Number.isFinite(trimEnd))) {
      showEmpty('暂无可展示的时间窗口');
      return;
    }
    // ticks 浏览页与实验无关：无交易信号竖线
    const sigs = [];
    // X 轴范围与三图同款：钉轴=窗口两端；非钉轴=窗口界 ∪ 本图时间标注（信号）位置
    let axisStart = trimStart;
    let axisEnd = trimEnd;
    if (!(win && win.pinned)) {
      for (const s of sigs) {
        if (s._t < axisStart) axisStart = s._t;
        if (s._t > axisEnd) axisEnd = s._t;
      }
    }
    this._lifecycleSignals = sigs;
    // 与主气泡散点图垂直对齐：X 轴范围与绘图区左右边界直接取主图最终布局
    // （主图 Y 轴标签占宽与窗口口径可能与本图不同，只复制窗口时间会让同一时刻
    // 在两图落在不同像素列）。主图未就绪时回落原窗口口径。
    const mainChart = this.chart;
    const mainX = mainChart && mainChart.scales && mainChart.scales.x;
    const mainRange = mainX && Number.isFinite(mainX.min) && Number.isFinite(mainX.max) && mainX.max > mainX.min
      ? { min: mainX.min, max: mainX.max }
      : null;
    this._bindLifecycleResizeSync();
    const start = mainRange ? mainRange.min : axisStart;
    const end = mainRange ? mainRange.max : axisEnd;
    const mapPatternPoints = (raw) => raw
      .filter(p => p && Number.isFinite(p.t) && p.patternType && p.patternType.id)
      .map(p => ({ ...p, _t: p.t }))
      .filter(p => p._t >= start && p._t <= end)
      .sort((a, b) => a._t - b._t);
    const patternPoints = mapPatternPoints(patternPointsRaw);
    const sellPatternPoints = mapPatternPoints(sellPatternPointsRaw);
    this._lifecyclePatternTypes = patternTypes;
    this._lifecycleSellPatternTypes = sellPatternTypes;
    this._lifecyclePatternPoints = patternPoints;
    this._lifecycleSellPatternPoints = sellPatternPoints;
    // 全生命周期逐帧评估命中（当前 pattern-types 配置驱动；当前窗口内的用于绘图/悬停）
    const mapPatternEval = (raw, side) => raw
      .filter(p => p && Number.isFinite(p.t) && p.patternType && p.patternType.id)
      .map(p => ({ ...p, _side: side, _t: p.t }))
      .sort((a, b) => a._t - b._t);
    const patternEvalAll = mapPatternEval(patternEvalRaw, 'buy');
    const sellPatternEvalAll = mapPatternEval(sellPatternEvalRaw, 'sell');
    this._lifecyclePatternEvalAll = patternEvalAll;
    this._lifecycleSellPatternEvalAll = sellPatternEvalAll;
    this._lifecyclePatternEvalPoints = patternEvalAll.filter(p => p._t >= start && p._t <= end);
    this._lifecycleSellPatternEvalPoints = sellPatternEvalAll.filter(p => p._t >= start && p._t <= end);
    // 分类段只在有 tick 的区块观察：相邻段之间的空区块时间（endTime → 下一段 startTime）
    // 类别状态延续上一段（状态机未观察到切换）。显示区间延展到下一段起点（左闭右开），
    // 色带与 hover 查段不留时间缝隙——否则落在空区块时间里的信号（如买入点位）会无类别；
    // 段原始 endTime/endBlock 保留（段表/悬停文案仍按原始段展示）。
    const sortedRaw = rawSegs.slice().sort((a, b) => a.startTime - b.startTime);
    const segs = sortedRaw
      .map((s, i) => {
        const next = sortedRaw[i + 1];
        const rawEnd = s.endTime == null ? end : s.endTime;
        const coverEnd = next
          ? (Number.isFinite(next.startTime) && next.startTime > s.startTime ? next.startTime : rawEnd)
          : Math.max(rawEnd, end);
        return { ...s, rawEnd, displayStart: Math.max(start, s.startTime), displayEnd: Math.min(end, coverEnd) };
      })
      .filter(s => Number.isFinite(s.displayStart) && Number.isFinite(s.displayEnd) && s.displayEnd > s.displayStart);
    const rsiInWindow = rsiSeries.filter(p => p.t >= start && p.t <= end);
    if (!segs.length && !rsiInWindow.length) {
      showEmpty('当前展示窗口内没有分类段或 RSI 点位');
      return;
    }

    if (data && data.available) {
      versionEl.textContent = `分类版本 ${data.classifierVersion || '—'} · ${data.source === 'backfill' ? '离线回填' : '引擎运行'}`;
    } else {
      versionEl.textContent = '此代币尚无生命周期分类 run · 仅显示 RSI 核心指标（折线灰色）';
    }
    // 图例：类别名称用文字，色块只是辅助；折线颜色=当时代币类别
    const present = new Map();
    for (const s of segs) present.set(s.tokenType, s);
    legend.textContent = '';
    for (const s of present.values()) {
      const item = document.createElement('span');
      item.className = 'inline-flex items-center gap-1.5 whitespace-nowrap';
      const sw = document.createElement('span');
      sw.style.cssText = `width:10px;height:10px;border-radius:2px;background:${this._lifecycleColor(s.family)};display:inline-block`;
      const tx = document.createElement('span');
      tx.textContent = s.label || s.tokenType;
      item.appendChild(sw); item.appendChild(tx); legend.appendChild(item);
    }
    if (!segs.length) {
      const item = document.createElement('span');
      item.className = 'inline-flex items-center gap-1.5 whitespace-nowrap';
      const sw = document.createElement('span');
      sw.style.cssText = 'width:10px;height:10px;border-radius:2px;background:#94a3b8;display:inline-block';
      const tx = document.createElement('span');
      tx.textContent = '无生命周期分类段';
      item.appendChild(sw); item.appendChild(tx); legend.appendChild(item);
    }
    {
      const item = document.createElement('span');
      item.className = 'inline-flex items-center gap-1.5 whitespace-nowrap text-gray-400';
      item.textContent = '━ 折线=动态生命周期 RSI（线色=当时类别；周期随交易块数增长）';
      legend.appendChild(item);
    }
    if ((this._lifecycleSignals || []).length) {
      for (const [txt, css] of [
        ['买入信号', 'border-top-color:rgba(52,211,153,0.75)'],
        ['卖出信号', 'border-top-color:rgba(248,113,113,0.75)'],
      ]) {
        const item = document.createElement('span');
        item.className = 'inline-flex items-center gap-1.5 whitespace-nowrap text-gray-400';
        const sw = document.createElement('span');
        sw.style.cssText = `width:10px;height:0;border-top:2px solid;display:inline-block;${css}`;
        const tx = document.createElement('span');
        tx.textContent = txt;
        item.appendChild(sw); item.appendChild(tx); legend.appendChild(item);
      }
    }
    {
      const seenPatterns = new Map();
      for (const p of (this._lifecyclePatternPoints || [])) {
        const pt = p.patternType || {};
        if (pt.id && !seenPatterns.has(pt.id)) seenPatterns.set(pt.id, pt);
      }
      for (const pt of seenPatterns.values()) {
        const item = document.createElement('span');
        item.className = 'inline-flex items-center gap-1.5 whitespace-nowrap';
        const sw = document.createElement('span');
        sw.textContent = '◆';
        sw.style.cssText = `color:${pt.color || '#94a3b8'};font-size:12px;line-height:1`;
        const tx = document.createElement('span');
        tx.textContent = `${pt.label || pt.id}（买入信号 · 点位模式）`;
        item.appendChild(sw); item.appendChild(tx); legend.appendChild(item);
      }
      const seenSell = new Map();
      for (const p of (this._lifecycleSellPatternPoints || [])) {
        const pt = p.patternType || {};
        if (pt.id && !seenSell.has(pt.id)) seenSell.set(pt.id, pt);
      }
      for (const pt of seenSell.values()) {
        const item = document.createElement('span');
        item.className = 'inline-flex items-center gap-1.5 whitespace-nowrap';
        const sw = document.createElement('span');
        sw.textContent = '▼';
        sw.style.cssText = `color:${pt.color || '#94a3b8'};font-size:12px;line-height:1`;
        const tx = document.createElement('span');
        tx.textContent = `${pt.label || pt.id}（卖出信号 · 点位模式）`;
        item.appendChild(sw); item.appendChild(tx); legend.appendChild(item);
      }
    }
    {
      // 逐帧命中（全生命周期表达式评估）：买卖配置里每个 patternType 都列出，0 命中同样展示
      for (const pt of (this._lifecyclePatternTypes || [])) {
        if (!pt || !pt.id) continue;
        const total = (this._lifecyclePatternEvalAll || []).filter(p => p.patternType && p.patternType.id === pt.id).length;
        const item = document.createElement('span');
        item.className = 'inline-flex items-center gap-1.5 whitespace-nowrap text-gray-400';
        const sw = document.createElement('span');
        sw.textContent = '●';
        sw.style.cssText = `color:${pt.color || '#94a3b8'};font-size:11px;line-height:1`;
        const tx = document.createElement('span');
        tx.textContent = `${pt.label || pt.id}（买入逐帧命中 ${total} 帧）`;
        item.appendChild(sw); item.appendChild(tx); legend.appendChild(item);
      }
      for (const pt of (this._lifecycleSellPatternTypes || [])) {
        if (!pt || !pt.id) continue;
        const item = document.createElement('span');
        item.className = 'inline-flex items-center gap-1.5 whitespace-nowrap text-gray-400';
        const sw = document.createElement('span');
        sw.textContent = '●';
        sw.style.cssText = `color:${pt.color || '#94a3b8'};font-size:11px;line-height:1`;
        const tx = document.createElement('span');
        if (pt.requiresPosition) {
          tx.textContent = `${pt.label || pt.id}（卖出 · 需持仓，仅信号分类）`;
        } else {
          const total = (this._lifecycleSellPatternEvalAll || []).filter(p => p.patternType && p.patternType.id === pt.id).length;
          tx.textContent = `${pt.label || pt.id}（卖出逐帧命中 ${total} 帧）`;
        }
        item.appendChild(sw); item.appendChild(tx); legend.appendChild(item);
      }
    }

    // 段表（不依赖颜色的精确读法）
    tbody.textContent = '';
    for (const s of segs) {
      const tr = document.createElement('tr');
      tr.className = 'border-t border-gray-700/60';
      const fmt = (ms) => ms == null ? '—' : new Date(ms).toLocaleString('zh-CN', { hour12: false });
      const cells = [
        fmt(s.startTime),
        s.endTime == null ? '—' : fmt(s.endTime),
        s.endBlock == null ? String(s.startBlock) : `${s.startBlock}–${s.endBlock}`,
        s.label || s.tokenType,
        s.endBlock == null ? '—' : String(Math.max(1, s.endBlock - s.startBlock + 1)),
        s.rule || '—',
      ];
      for (const c of cells) {
        const td = document.createElement('td');
        td.className = 'py-1 pr-3 whitespace-nowrap';
        td.textContent = c;
        tr.appendChild(td);
      }
      tbody.appendChild(tr);
    }
    const patternTbody = document.getElementById('pattern-table-body');
    if (patternTbody) {
      patternTbody.textContent = '';
      const fmtPatternT = (ms) => ms == null ? '—' : new Date(ms).toLocaleString('zh-CN', { hour12: false });
      const allPatternPoints = [
        ...(this._lifecyclePatternPoints || []).map(p => ({ ...p, _side: 'buy' })),
        ...(this._lifecycleSellPatternPoints || []).map(p => ({ ...p, _side: 'sell' })),
      ].sort((a, b) => a._t - b._t || (a._side === 'buy' ? -1 : 1));
      for (const p of allPatternPoints) {
        const tr = document.createElement('tr');
        tr.className = 'border-t border-gray-700/60';
        const pt = p.patternType || {};
        const actionLabel = p.action === 'buy' ? '买入' : (p.action === 'sell' ? '卖出' : (p.action || '—'));
        const cells = [
          fmtPatternT(p._t),
          actionLabel,
          pt.label || '—',
          pt.id || '—',
          p.tokenType || '—',
          p.strategyName || p.reason || '—',
        ];
        for (const c of cells) {
          const td = document.createElement('td');
          td.className = 'py-1 pr-3 whitespace-nowrap';
          td.textContent = c;
          tr.appendChild(td);
        }
        patternTbody.appendChild(tr);
      }
    }
    const patternEvalTbody = document.getElementById('pattern-eval-table-body');
    if (patternEvalTbody) {
      patternEvalTbody.textContent = '';
      const fmtEvalT = (ms) => ms == null ? '—' : new Date(ms).toLocaleString('zh-CN', { hour12: false });
      const evalAll = [
        ...(this._lifecyclePatternEvalAll || []).map(p => ({ ...p, _side: 'buy' })),
        ...(this._lifecycleSellPatternEvalAll || []).map(p => ({ ...p, _side: 'sell' })),
      ].sort((a, b) => a._t - b._t || (a._side === 'buy' ? -1 : 1));
      const EVAL_ROW_LIMIT = 2000;
      for (const p of evalAll.slice(0, EVAL_ROW_LIMIT)) {
        const tr = document.createElement('tr');
        tr.className = 'border-t border-gray-700/60';
        const pt = p.patternType || {};
        const cells = [
          fmtEvalT(p._t),
          p.blockNumber == null ? '—' : String(p.blockNumber),
          p._side === 'sell' ? '卖出' : '买入',
          pt.label || '—',
          pt.id || '—',
          p.tokenType || '—',
        ];
        for (const c of cells) {
          const td = document.createElement('td');
          td.className = 'py-1 pr-3 whitespace-nowrap';
          td.textContent = c;
          tr.appendChild(td);
        }
        patternEvalTbody.appendChild(tr);
      }
      if (evalAll.length > EVAL_ROW_LIMIT) {
        const tr = document.createElement('tr');
        const td = document.createElement('td');
        td.colSpan = 6;
        td.className = 'py-1 text-gray-400';
        td.textContent = `共 ${evalAll.length} 帧命中，仅列出前 ${EVAL_ROW_LIMIT} 帧`;
        tr.appendChild(td);
        patternEvalTbody.appendChild(tr);
      }
    }

    canvas.style.display = 'block';
    empty.classList.add('hidden');
    empty.style.display = 'none';
    destroyChart();
    this._alignLifecyclePadToMain(this.chart);
    this._lifecycleSegments = segs;
    this._lifecycleRsiSeries = rsiSeries;
    this._lifecycleWindow = { start, end };
    this._lifecyclePatternTypes = patternTypes;
    this._lifecycleSellPatternTypes = sellPatternTypes;
    this._lifecyclePatternPoints = patternPoints;
    this._lifecycleSellPatternPoints = sellPatternPoints;
    // destroyChart 会清空逐帧命中缓存；图表创建前重新落位（轨道/悬停依赖）
    this._lifecyclePatternEvalAll = patternEvalAll;
    this._lifecyclePatternEvalPoints = patternEvalAll.filter(p => p._t >= start && p._t <= end);
    this._lifecycleSellPatternEvalAll = sellPatternEvalAll;
    this._lifecycleSellPatternEvalPoints = sellPatternEvalAll.filter(p => p._t >= start && p._t <= end);
    const self = this;
    const plugin = {
      id: 'lifecycleBand',
      afterDatasetsDraw(chart) { self._drawLifecycleBand(chart); },
    };
    this.lifecycleChart = new Chart(canvas.getContext('2d'), {
      type: 'line',
      data: {
        datasets: [{
          data: [{ x: start, y: 0 }, { x: end, y: 0 }],
          borderWidth: 0, pointRadius: 0, pointHoverRadius: 0, fill: false,
        }],
      },
      options: {
        responsive: true, maintainAspectRatio: false, animation: false,
        layout: { padding: { left: 0, right: 0, top: 2, bottom: 0 } },
        scales: {
          // X 轴与散点图/K线图/Holder 同款（同一窗口范围 + 同款时间刻度格式与上限）
          x: {
            type: 'time',
            // 主图就绪时钉到主图最终范围（保证同像素映射）；否则回落原钉轴/建议范围
            ...(mainRange || (win && win.pinned) ? { min: start, max: end } : { suggestedMin: start, suggestedMax: end }),
            time: {
              tooltipFormat: 'HH:mm:ss',
              displayFormats: { second: 'HH:mm:ss', minute: 'HH:mm', hour: 'MM-dd HH:mm' },
            },
            ticks: { font: { size: 10 }, maxTicksLimit: 12, autoSkip: true },
            title: { display: true, text: '时间' },
          },
          y: { display: false, min: -1, max: 1 },
        },
        plugins: { legend: { display: false }, tooltip: { enabled: false } },
        onHover: (event, _els, chart) => self._onLifecycleHover(event, chart),
      },
      plugins: [plugin],
    });
    canvas.onmouseleave = () => {
      self._lifecycleHoverTime = null;
      if (tooltip) tooltip.classList.add('hidden');
      if (self.lifecycleChart) self.lifecycleChart.draw();
    };
  }

  _drawLifecycleBand(chart) {
    const area = chart.chartArea;
    const x = chart.scales && chart.scales.x;
    if (!area || !x) return;
    const ctx = chart.ctx;
    const bandH = 22;
    const bandBottom = area.bottom - 2;
    const bandTop = bandBottom - bandH;
    const rsiTop = area.top + 10;
    // 点位模式逐帧命中轨道（全生命周期逐帧评估）：每个当前窗口内有命中的
    // patternType 一条轨道，位于 ◆ 买入信号点上方；无命中的模式不占轨道（图例仍列 0 帧）。
    const evalPts = this._lifecyclePatternEvalPoints || [];
    const sellEvalPts = this._lifecycleSellPatternEvalPoints || [];
    const evalLanes = [];
    for (const def of (this._lifecyclePatternTypes || [])) {
      if (!def || !def.id) continue;
      const hits = evalPts.filter(p => p.patternType && p.patternType.id === def.id);
      if (hits.length) evalLanes.push({ def, hits, side: 'buy' });
    }
    for (const def of (this._lifecycleSellPatternTypes || [])) {
      if (!def || !def.id || def.requiresPosition) continue;
      const hits = sellEvalPts.filter(p => p.patternType && p.patternType.id === def.id);
      if (hits.length) evalLanes.push({ def, hits, side: 'sell' });
    }
    const hasSellMarks = (this._lifecycleSellPatternPoints || []).length > 0;
    const lanesBottom = bandTop - (hasSellMarks ? 32 : 12);
    const laneAvail = Math.max(0, lanesBottom - (rsiTop + 24));
    let evalLanesShown = evalLanes;
    if (evalLanesShown.length && evalLanesShown.length * 2 > laneAvail) {
      evalLanesShown = evalLanesShown.slice(0, Math.max(0, Math.floor(laneAvail / 2)));
    }
    const laneH = evalLanesShown.length
      ? Math.max(2, Math.min(5, Math.floor(laneAvail / evalLanesShown.length)))
      : 0;
    const lanesTop = lanesBottom - evalLanesShown.length * laneH;
    let rsiBottom = evalLanesShown.length ? lanesTop - 6 : bandTop - (hasSellMarks ? 32 : 14);
    if (rsiBottom < rsiTop + 24) rsiBottom = rsiTop + 24;
    const yOfRsi = (v) => rsiBottom - (Math.max(0, Math.min(100, v)) / 100) * (rsiBottom - rsiTop);
    ctx.save();
    ctx.beginPath(); ctx.rect(area.left, area.top, area.right - area.left, area.bottom - area.top); ctx.clip();

    // RSI 参考网格线 30/50/70 + 刻度数字（30/70 阈值虚线、50 中性实线细网格）
    ctx.font = '10px system-ui, -apple-system, sans-serif';
    ctx.textBaseline = 'middle';
    for (const level of [30, 50, 70]) {
      const py = yOfRsi(level);
      const threshold = level !== 50;
      ctx.strokeStyle = threshold ? 'rgba(148,163,184,0.26)' : 'rgba(148,163,184,0.14)';
      ctx.lineWidth = 1;
      ctx.setLineDash(threshold ? [3, 4] : []);
      ctx.beginPath(); ctx.moveTo(area.left, py); ctx.lineTo(area.right, py); ctx.stroke();
      ctx.fillStyle = 'rgba(148,163,184,0.80)';
      ctx.fillText(String(level), area.left + 3, py - 6);
    }
    ctx.setLineDash([]);
    ctx.fillStyle = 'rgba(203,213,225,0.85)';
    ctx.fillText('RSI', area.left + 3, area.top + 4);

    // 信号竖线（在 RSI/色带之下，细线）
    for (const s of (this._lifecycleSignals || [])) {
      const px = x.getPixelForValue(s._t);
      if (px < area.left || px > area.right) continue;
      ctx.strokeStyle = s.action === 'buy' ? 'rgba(52,211,153,0.48)' : 'rgba(248,113,113,0.48)';
      ctx.lineWidth = 1;
      ctx.beginPath(); ctx.moveTo(px, area.top + 2); ctx.lineTo(px, area.bottom); ctx.stroke();
    }
    // 点位模式（patternType）标记：买入 = 生命周期色带上方第一行小菱形 ◆；
    // 卖出 = 第一行之上小倒三角 ▼（颜色=模式配置色；图例/悬停/表格给名称）。
    for (const p of (this._lifecyclePatternPoints || [])) {
      const px = x.getPixelForValue(p._t);
      if (px < area.left || px > area.right) continue;
      const color = this._patternPointColor(p);
      const py = bandTop - 7;
      const r = 4.2;
      ctx.save();
      ctx.fillStyle = color;
      ctx.strokeStyle = 'rgba(15,23,42,0.95)';
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(px, py - r);
      ctx.lineTo(px + r, py);
      ctx.lineTo(px, py + r);
      ctx.lineTo(px - r, py);
      ctx.closePath();
      ctx.fill(); ctx.stroke();
      const pt = p.patternType || {};
      const short = pt.shortLabel || '';
      if (short && px > area.left + 10 && px < area.right - 28) {
        ctx.font = '9px system-ui, -apple-system, sans-serif';
        // 短名用文本色（灰白）而不是系列色：颜色由左侧菱形承担，避免与类别色混淆
        ctx.fillStyle = '#e5e7eb';
        ctx.textBaseline = 'bottom';
        ctx.fillText(short, px + 6, py - 1);
      }
      ctx.restore();
    }
    for (const p of (this._lifecycleSellPatternPoints || [])) {
      const px = x.getPixelForValue(p._t);
      if (px < area.left || px > area.right) continue;
      const color = this._patternPointColor(p);
      const py = bandTop - 20;
      const r = 4.2;
      ctx.save();
      ctx.fillStyle = color;
      ctx.strokeStyle = 'rgba(15,23,42,0.95)';
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(px, py + r);
      ctx.lineTo(px + r, py - r);
      ctx.lineTo(px - r, py - r);
      ctx.closePath();
      ctx.fill(); ctx.stroke();
      const pt = p.patternType || {};
      const short = pt.shortLabel || '';
      if (short && px > area.left + 10 && px < area.right - 28) {
        ctx.font = '9px system-ui, -apple-system, sans-serif';
        ctx.fillStyle = '#e5e7eb';
        ctx.textBaseline = 'middle';
        ctx.fillText(short, px + 6, py);
      }
      ctx.restore();
    }

    // 动态生命周期 RSI 折线：按点位所处生命周期的 family 着色
    const win = this._lifecycleWindow || {};
    const start = win.start != null ? win.start : -Infinity;
    const end = win.end != null ? win.end : Infinity;
    const pts = (this._lifecycleRsiSeries || []).filter(
      p => Number.isFinite(p.rsiLife) && p.t >= start && p.t <= end,
    );
    if (pts.length === 1) {
      const p = pts[0];
      const cx = x.getPixelForValue(p.t);
      const cy = yOfRsi(p.rsiLife);
      ctx.fillStyle = '#1f2937';
      ctx.beginPath(); ctx.arc(cx, cy, 4.5, 0, Math.PI * 2); ctx.fill();
      ctx.fillStyle = this._lifecycleRsiColor(p);
      ctx.beginPath(); ctx.arc(cx, cy, 2.8, 0, Math.PI * 2); ctx.fill();
    } else if (pts.length > 1) {
      const strokes = [];
      for (let i = 1; i < pts.length; i++) {
        const a = pts[i - 1];
        const b = pts[i];
        const ax = x.getPixelForValue(a.t);
        const bx = x.getPixelForValue(b.t);
        if (bx < area.left - 2 || ax > area.right + 2) continue;
        strokes.push({
          ax, ay: yOfRsi(a.rsiLife), bx, by: yOfRsi(b.rsiLife),
          color: this._lifecycleRsiColor(b.family ? b : (a.family ? a : null)),
        });
      }
      ctx.lineJoin = 'round';
      ctx.lineCap = 'round';
      // 先铺一层卡片底色描边，把折线从 30/50/70 参考线里托出来，再画类别色折线
      ctx.lineWidth = 4;
      ctx.strokeStyle = '#1f2937';
      for (const sg of strokes) {
        ctx.beginPath(); ctx.moveTo(sg.ax, sg.ay); ctx.lineTo(sg.bx, sg.by); ctx.stroke();
      }
      ctx.lineWidth = 2;
      for (const sg of strokes) {
        ctx.strokeStyle = sg.color;
        ctx.beginPath(); ctx.moveTo(sg.ax, sg.ay); ctx.lineTo(sg.bx, sg.by); ctx.stroke();
      }
    }

    // 点位模式逐帧命中轨道（圆点=该区块帧表达式命中；轨迹=配置色）
    if (evalLanesShown.length) {
      for (let li = 0; li < evalLanesShown.length; li++) {
        const lane = evalLanesShown[li];
        const cy = lanesTop + li * laneH + laneH / 2;
        ctx.strokeStyle = 'rgba(148,163,184,0.10)';
        ctx.lineWidth = 1;
        ctx.beginPath(); ctx.moveTo(area.left, cy); ctx.lineTo(area.right, cy); ctx.stroke();
        const color = lane.def.color || '#94a3b8';
        const r = Math.max(1.4, Math.min(2.2, laneH / 2 - 0.4));
        ctx.fillStyle = color;
        for (const h of lane.hits) {
          const px = x.getPixelForValue(h._t);
          if (px < area.left - 1 || px > area.right + 1) continue;
          ctx.beginPath(); ctx.arc(px, cy, r, 0, Math.PI * 2); ctx.fill();
        }
      }
    }

    // 生命周期类别色带（底部条带；颜色只辅助，图例/悬停/段表给精确名称）
    if (!(this._lifecycleSegments || []).length) {
      ctx.fillStyle = 'rgba(148,163,184,0.16)';
      ctx.fillRect(area.left + 1, bandTop, Math.max(1, area.right - area.left - 2), bandH);
      ctx.font = '11px system-ui, -apple-system, sans-serif';
      ctx.fillStyle = 'rgba(203,213,225,0.78)';
      ctx.textBaseline = 'middle';
      ctx.fillText('无生命周期分类段（仅 RSI）', area.left + 6, bandTop + bandH / 2);
    } else {
      const otherColor = this._lifecycleColors().other;
      for (const s of (this._lifecycleSegments || [])) {
        const x0 = Math.max(area.left, x.getPixelForValue(s.displayStart));
        const x1 = Math.min(area.right, x.getPixelForValue(s.displayEnd));
        if (!(x1 > x0)) continue;
        const color = this._lifecycleColor(s.family);
        const gap = (x1 - x0) > 4 ? 1 : 0;
        const bx = x0 + gap;
        const bw = Math.max(1, x1 - x0 - gap * 2);
        ctx.fillStyle = color;
        ctx.fillRect(bx, bandTop, bw, bandH);
        if (color === otherColor) {
          // 未分类=中性灰 + 45° 斜纹（不占分类色相；与有色类别的色觉缺陷分离靠纹理兜底）
          ctx.save();
          ctx.beginPath(); ctx.rect(bx, bandTop, bw, bandH); ctx.clip();
          ctx.strokeStyle = 'rgba(15,23,42,0.32)';
          ctx.lineWidth = 2;
          for (let sx = bx - bandH; sx < bx + bw + bandH; sx += 8) {
            ctx.beginPath(); ctx.moveTo(sx, bandBottom); ctx.lineTo(sx + bandH, bandTop); ctx.stroke();
          }
          ctx.restore();
        }
        if ((x1 - x0) > 36) {
          ctx.font = '600 11px system-ui, -apple-system, sans-serif';
          ctx.fillStyle = this._lifecycleInk(s.family);
          ctx.textBaseline = 'middle';
          const label = s.label || s.tokenType;
          const maxW = (x1 - x0) - 8;
          let text = label;
          while (text.length > 1 && ctx.measureText(text).width > maxW) text = text.slice(0, -1);
          if (text !== label) text = text.slice(0, -1) + '…';
          ctx.fillText(text, x0 + 4, bandTop + bandH / 2);
        }
      }
    }

    if (this._lifecycleHoverTime != null) {
      const px = x.getPixelForValue(this._lifecycleHoverTime);
      if (px >= area.left && px <= area.right) {
        ctx.strokeStyle = 'rgba(229,231,235,0.55)';
        ctx.lineWidth = 1;
        ctx.beginPath(); ctx.moveTo(px, area.top); ctx.lineTo(px, area.bottom); ctx.stroke();
      }
    }
    ctx.restore();
  }

  _onLifecycleHover(event, chart) {
    const tooltip = document.getElementById('lifecycle-tooltip');
    const canvas = document.getElementById('lifecycle-chart');
    const wrapper = document.getElementById('lifecycle-chart-wrapper');
    if (!tooltip || !canvas || !wrapper || !event || event.x == null || !chart.scales || !chart.scales.x) return;
    const t = chart.scales.x.getValueForPixel(event.x);
    this._lifecycleHoverTime = t;
    const segs = this._lifecycleSegments || [];
    let idx = -1;
    for (let i = 0; i < segs.length; i++) {
      if (t >= segs[i].displayStart && t < segs[i].displayEnd) { idx = i; break; }
    }
    const rsiSeries = this._lifecycleRsiSeries || [];
    let rsiPt = null;
    for (const p of rsiSeries) {
      if (p.t <= t + 1) rsiPt = p; else break;
    }
    if (!rsiPt && rsiSeries.length && t < rsiSeries[0].t) rsiPt = rsiSeries[0];
    if (idx < 0 && !rsiPt) {
      tooltip.classList.add('hidden');
      chart.draw();
      return;
    }
    const s = idx >= 0 ? segs[idx] : null;
    const prev = idx > 0 ? segs[idx - 1] : null;
    const fmt = (ms) => new Date(ms).toLocaleString('zh-CN', { hour12: false });
    const fmtN = (v, d = 1) => Number.isFinite(v) ? v.toFixed(d) : '—';
    tooltip.textContent = '';
    const line = (text, cls = '') => {
      const div = document.createElement('div');
      if (cls) div.className = cls;
      div.textContent = text;
      tooltip.appendChild(div);
    };
    const head = document.createElement('div');
    head.className = 'font-semibold text-white mb-1 flex items-center gap-1.5';
    const sw = document.createElement('span');
    const headColor = s ? this._lifecycleColor(s.family) : this._lifecycleRsiColor(rsiPt);
    sw.style.cssText = `width:9px;height:9px;border-radius:2px;background:${headColor};display:inline-block`;
    head.appendChild(sw);
    head.appendChild(document.createTextNode(s ? (s.label || s.tokenType) : 'RSI 核心指标'));
    tooltip.appendChild(head);
    if (s) {
      line(`${fmt(s.startTime)} → ${s.endTime == null ? '观察中' : fmt(s.endTime)}`);
      line(`区块 ${s.startBlock}${s.endBlock == null ? '' : '–' + s.endBlock} · 持续 ${s.endBlock == null ? '—' : Math.max(1, s.endBlock - s.startBlock + 1)} 区块`);
      if (prev) line(`上一个类别：${prev.label || prev.tokenType}`, 'text-gray-400');
      line(`切换依据：${s.rule || '—'}`, 'text-gray-400');
    } else {
      line('当前点位无生命周期分类段', 'text-gray-400');
    }
    if (rsiPt) {
      const period = Number.isFinite(rsiPt.rsiLifePeriod) ? Math.round(rsiPt.rsiLifePeriod) : '—';
      line(`动态 RSI: ${fmtN(rsiPt.rsiLife)} · 周期 ${period} · 上一块 ${fmtN(rsiPt.rsiLifePrev)} · Δ ${fmtN(rsiPt.rsiLifeDelta ?? (Number.isFinite(rsiPt.rsiLife) && Number.isFinite(rsiPt.rsiLifePrev) ? rsiPt.rsiLife - rsiPt.rsiLifePrev : NaN))}`, 'text-gray-200 mt-1');
      line(`固定块 RSI 2/6/20/50: ${fmtN(rsiPt.rsiBlock2)} / ${fmtN(rsiPt.rsiBlock6)} / ${fmtN(rsiPt.rsiBlock20)} / ${fmtN(rsiPt.rsiBlock50)}`, 'text-gray-400');
      line(`价格较上块收盘: ${fmtN(rsiPt.priceVsPrevBlockClosePct)}% · 量能收缩: ${fmtN(rsiPt.blockVolShrinkPct)}% · 量能3块均: ${fmtN(rsiPt.blockVolMa3Bnb, 3)} BNB`, 'text-gray-400');
    }
    if (s) {
      const ev = s.evidence && typeof s.evidence === 'object' ? Object.entries(s.evidence) : [];
      if (ev.length) {
        const parts = ev.slice(0, 10).map(([k, v]) => `${k}=${typeof v === 'number' ? (Number.isInteger(v) ? v : v.toFixed(2)) : String(v)}`);
        line('因子：' + parts.join(' · '), 'text-gray-400 break-words');
      }
    }
    const near = (this._lifecycleSignals || []).filter(sig => Math.abs(sig._t - t) <= 2500)
      .sort((a, b) => Math.abs(a._t - t) - Math.abs(b._t - t))[0];
    if (near) {
      const meta = near.metadata || {};
      const pt = meta.pointType && (meta.pointType.type || meta.pointType);
      const _lc = meta.tokenLifecycle || (meta.pointType && meta.pointType.tokenLifecycle);
      const lt = _lc && (_lc.tokenType || _lc.type);
      const mpt = meta.patternType && (meta.patternType.label || meta.patternType.id);
      line(`附近信号：${near.action === 'buy' ? '买入' : '卖出'}${pt ? ' · 点位 ' + pt : ''}${lt ? ' · 当时类别 ' + lt : ''}${mpt ? ' · 点位模式 ' + mpt : ''}`, 'text-gray-300 mt-1');
    }
    const allPatternPoints = [
      ...(this._lifecyclePatternPoints || []).map(p => ({ ...p, _side: 'buy' })),
      ...(this._lifecycleSellPatternPoints || []).map(p => ({ ...p, _side: 'sell' })),
    ];
    const nearPattern = allPatternPoints.filter(p => Math.abs(p._t - t) <= 2500)
      .sort((a, b) => Math.abs(a._t - t) - Math.abs(b._t - t))[0];
    if (nearPattern) {
      const pt = nearPattern.patternType || {};
      const def = (this._lifecyclePatternTypes || []).concat(this._lifecycleSellPatternTypes || []).find(x => x && x.id === pt.id);
      const sideLabel = nearPattern._side === 'sell' ? '卖出' : '买入';
      line(`点位模式（${sideLabel}）：${pt.label || pt.id || '—'}（${pt.id || '—'}）`, 'text-gray-200 mt-1');
      if (nearPattern.tokenType) line(`当时盘面：${nearPattern.tokenType}`, 'text-gray-400');
      if (nearPattern.strategyName) line(`触发策略：${nearPattern.strategyName}`, 'text-gray-400');
      if (nearPattern._side === 'sell' && Number.isFinite(nearPattern.profitPercent)) line(`当时浮盈：${nearPattern.profitPercent.toFixed(2)}%`, 'text-gray-400');
      if (def && def.description) line(`模式定义：${def.description}`, 'text-gray-400 break-words');
      if (def && def.otherRequirements) line(`其它要求：${def.otherRequirements}`, 'text-gray-400 break-words');
    }
    const evalPtsWin = [
      ...(this._lifecyclePatternEvalPoints || []).map(p => ({ ...p, _side: 'buy' })),
      ...(this._lifecycleSellPatternEvalPoints || []).map(p => ({ ...p, _side: 'sell' })),
    ];
    if (evalPtsWin.length) {
      let nearestT = null;
      let nearestDt = Infinity;
      for (const p of evalPtsWin) {
        const dt = Math.abs(p._t - t);
        if (dt < nearestDt) { nearestDt = dt; nearestT = p._t; }
      }
      if (nearestT != null && nearestDt <= 2500) {
        const frameHits = evalPtsWin.filter(p => p._t === nearestT);
        for (const p of frameHits) {
          const pt = p.patternType || {};
          const def = (this._lifecyclePatternTypes || []).concat(this._lifecycleSellPatternTypes || []).find(x => x && x.id === pt.id);
          const sideLabel = p._side === 'sell' ? '卖出' : '买入';
          line(`逐帧命中（${sideLabel}）：${pt.label || pt.id}（${pt.shortLabel || pt.label || pt.id}） · ${fmt(nearestT)} · 区块 ${p.blockNumber == null ? '—' : p.blockNumber}${p.tokenType ? ' · 当时盘面 ' + p.tokenType : ''}`, 'text-gray-200 mt-1');
          if (def && def.description) line(`模式定义：${def.description}`, 'text-gray-400 break-words');
          if (def && def.otherRequirements) line(`其它要求：${def.otherRequirements}`, 'text-gray-400 break-words');
        }
      }
    }
    tooltip.classList.remove('hidden');
    const cr = canvas.getBoundingClientRect();
    const wr = wrapper.getBoundingClientRect();
    let left = cr.left - wr.left + event.x + 12;
    let top = cr.top - wr.top + 4;
    const tw = tooltip.offsetWidth || 220;
    if (left + tw > wrapper.clientWidth - 8) left = Math.max(8, cr.left - wr.left + event.x - tw - 12);
    tooltip.style.left = `${left}px`;
    tooltip.style.top = `${Math.max(4, top)}px`;
    chart.draw();
  }


  // ── 工具 ────────────────────────────────────────────────────
  _fmtBnb(b) {
    const v = Number(b) || 0;
    if (v === 0) return '0';
    if (v < 0.01) return v.toExponential(2);
    if (v < 1) return v.toFixed(4);
    if (v < 100) return v.toFixed(4);
    return v.toFixed(2);
  }
  _formatNum(n) {
    if (n === 0) return '0';
    if (Math.abs(n) < 0.001) return n.toExponential(2);
    if (Math.abs(n) >= 1e6) return (n / 1e6).toFixed(2) + 'M';
    if (Math.abs(n) >= 1e3) return (n / 1e3).toFixed(2) + 'K';
    return n.toFixed(4);
  }
  _esc(s) {
    if (s == null) return '';
    return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  }
  _shortAddr(a) { return a ? `${a.slice(0, 6)}...${a.slice(-4)}` : '-'; }
}

window.addEventListener('DOMContentLoaded', () => { new TokenTicksPage(); });
