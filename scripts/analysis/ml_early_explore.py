#!/usr/bin/env python3
"""早期买点 ML 流程复现工具（T545/T546/T559）。

在 `richer-cli ml-dataset` 生成的 8 窗数据集（features.f32.gz + rows.jsonl.gz +
meta.json）上复现：
  1. 早期口径子集：priced 帧且 ta_min <= tradable_age_sec < ta_max
     且 tokenAgeSec <= token_age_max（默认 0 <= ta < 12、tokenAge <= 60）。
  2. eval 模式：评估内置参考表达式（E-A~E-F 追高/动量型 + C6 低位回调型）
     或 --expr-file/--expr 指定的表达式；同时输出行口径与 token 首帧口径
     （token 首帧近似引擎 maxExecutions=1 的首次触发）。
  3. mine 模式：复现 T546 的单因子阈值扫描 + pair/triple 组合挖掘（token 哈希
     70/15/15 train/valid/test，seed=42），输出 top expressions。

用法（本地/远程均可；数据在 182 时请在 182 跑）：
  python3 scripts/analysis/ml_early_explore.py \
    --dir /home/ubuntu/ml-8win/g01 --dir /home/ubuntu/ml-8win/g02 \
    --dir /home/ubuntu/ml-8win/g03 --dir /home/ubuntu/ml-4win/w3 \
    --dir /home/ubuntu/ml-4win/w2 --dir /home/ubuntu/ml-4win/w1 \
    --dir /home/ubuntu/ml-4win/w0 --dir /home/ubuntu/ml-8win/wp1 \
    --mode both --out /tmp/ml_early_explore.json
"""
import argparse
import gzip
import hashlib
import json
import math
import os
import re
import sys
from collections import OrderedDict

import numpy as np
import pandas as pd

# 参考表达式（均为早期子集上的 arm 条件；共同前缀由本工具施加：
# tokenType 7 类 + tradableAgeSec < 12 + tokenAgeSec <= 60；C6 来自 T545 低位约束扫描）
REFERENCE_EXPRS = [
    ("E-A", "早期广谱参与", "uniqueTraderCount >= 20 AND launchBuyBundleWaves >= 2 AND curBlockBuyBnb >= 0.0198"),
    ("E-B", "低集中度加速", "uniqueTraderCount >= 20 AND top1HolderCircPct <= 10.0236 AND launchBuyBundleWaves >= 2"),
    ("E-C", "微捆绑扩散", "uniqueTraderCount >= 20 AND microBundleBlockCount >= 1 AND holdersExDust >= 21"),
    ("E-D", "多块均匀上涨", "tradedBlkConcPct <= 25.483"),
    ("E-E", "低集中度+低往返+启动波", "launchBuyBundleWaves >= 2 AND top2HolderCircPct <= 18.3829 AND exactRoundTripWalletSharePct <= 7.69"),
    ("E-F", "开盘路由聚合买盘", "tradesRouterPct >= 90.7085 AND gmgnRouterBuySharePct <= 7.35 AND buyTickBnb >= 0.0357269"),
    ("C6", "早期回调承接", "rsiLife <= 70 AND marketCap >= 8 AND marketCap <= 20 AND currentVsLaunchPct <= 120 AND drawdownFromHighest <= -5 AND (holderTrendStrengthScore >= 80 OR holderRecent4BlockNetChange >= 12)"),
]

# 与 T546 挖掘脚本完全一致的排除键（绝对价格/时间/跨市场键）
ABS_EXCLUDE = {
    "buyExecutedPriceBnb", "buyPrice", "buyPriceBnb", "collectionPrice",
    "currentPrice", "currentPriceBnb", "firstPrice", "firstPriceBnb",
    "highestPrice", "highestPriceSinceLastBuy", "highestPriceTimestamp",
    "launchPrice", "fdv", "tradableAgeSec",
}
MARKET_ALLOW = {"marketCap", "marketFlowBsRatio10m", "marketFlowBuySellRatio10m"}


def _feature_ok(k):
    if k in ABS_EXCLUDE or "Timestamp" in k:
        return False
    if k.startswith("market") and k not in MARKET_ALLOW:
        return False
    return True


# ---------------------------------------------------------------------------
# expression parser/evaluator (numeric comparisons + AND/OR/parentheses, null -> false)
# ---------------------------------------------------------------------------
_TOK_RE = re.compile(r"\s*(>=|<=|==|!=|>|<|\(|\)|\bAND\b|\bOR\b|[A-Za-z_][A-Za-z0-9_]*|[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?)")


def parse_expr(expr):
    tokens = []
    pos = 0
    while pos < len(expr):
        m = _TOK_RE.match(expr, pos)
        if not m:
            raise ValueError(f"cannot parse expression at {expr[pos:]!r}: {expr}")
        tok = m.group(1)
        tokens.append(tok)
        pos = m.end()
    idx = 0

    def peek():
        return tokens[idx] if idx < len(tokens) else None

    def take():
        nonlocal idx
        t = tokens[idx]
        idx += 1
        return t

    def parse_or():
        node = parse_and()
        while peek() == "OR":
            take()
            node = ("or", node, parse_and())
        return node

    def parse_and():
        node = parse_atom()
        while peek() == "AND":
            take()
            node = ("and", node, parse_atom())
        return node

    def parse_atom():
        if peek() == "(":
            take()
            node = parse_or()
            if peek() != ")":
                raise ValueError(f"missing ')' in {expr}")
            take()
            return node
        ident = take()
        if not re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", ident):
            raise ValueError(f"expected identifier, got {ident!r} in {expr}")
        op = take()
        if op not in (">=", "<=", "==", "!=", ">", "<"):
            raise ValueError(f"expected comparison operator after {ident}, got {op!r} in {expr}")
        num = take()
        try:
            val = float(num)
        except ValueError:
            raise ValueError(f"expected numeric literal, got {num!r} in {expr}")
        return ("cmp", ident, op, val)

    node = parse_or()
    if idx != len(tokens):
        raise ValueError(f"trailing tokens {tokens[idx:]} in {expr}")
    return node


def collect_identifiers(node, out):
    if node[0] in ("and", "or"):
        collect_identifiers(node[1], out)
        collect_identifiers(node[2], out)
    else:
        out.add(node[1])


def eval_node(node, env):
    kind = node[0]
    if kind == "and":
        return eval_node(node[1], env) & eval_node(node[2], env)
    if kind == "or":
        return eval_node(node[1], env) | eval_node(node[2], env)
    _, ident, op, val = node
    x = env[ident]
    # NaN/Inf 比较为 False（引擎 null 比较 false 的语义；expr 均数值比较）
    with np.errstate(invalid="ignore"):
        if op == ">=":
            return x >= val
        if op == "<=":
            return x <= val
        if op == ">":
            return x > val
        if op == "<":
            return x < val
        if op == "==":
            return x == val
        if op == "!=":
            return x != val
    raise ValueError(op)


# ---------------------------------------------------------------------------
# loading
# ---------------------------------------------------------------------------
def meta_window_name(d):
    meta = json.load(open(os.path.join(d, "meta.json")))
    return meta.get("window") or os.path.basename(os.path.normpath(d))


def prepare_order(df, X=None):
    order = np.argsort(df["fire_ts_ms"].to_numpy(dtype=float))
    df = df.iloc[order].reset_index(drop=True)
    if X is not None:
        X = X[order]
    return df, X


def make_context(df, seed=42):
    wins = list(OrderedDict.fromkeys(df["window"].astype(str).tolist()))
    widx = {w: i for i, w in enumerate(wins)}
    wcode = np.array([widx[w] for w in df["window"].astype(str)], dtype=int)
    tw_code, _ = pd.factorize(df["window"].astype(str) + "|" + df["token"].astype(str))
    uids = (df["window"].astype(str) + "|" + df["token"].astype(str).str.lower()).to_numpy()
    hmap = {u: int(hashlib.sha1(f"{seed}:{u}".encode()).hexdigest()[:8], 16) % 100 for u in set(uids)}
    grp = np.array([hmap[u] for u in uids], dtype=int)
    return {
        "wins": wins, "wcode": wcode, "tw_code": np.asarray(tw_code),
        "y": df["pnl_pct"].to_numpy(dtype=float),
        "tr": grp < 70, "va": (grp >= 70) & (grp < 85), "te": grp >= 85,
    }


def first_stats(sel, ctx):
    sel = np.asarray(sel, dtype=bool)
    n = int(sel.sum())
    if n == 0:
        return None
    y = ctx["y"]
    yy = y[sel]
    idx_sel = np.flatnonzero(sel)
    tw = ctx["tw_code"]
    u, idx = np.unique(tw[sel], return_index=True)
    pos = idx_sel[idx]
    ff = yy[idx]
    wsel = ctx["wcode"][pos]
    wf = np.zeros(len(ctx["wins"]))
    wwf = np.zeros(len(ctx["wins"]))
    wn = np.zeros(len(ctx["wins"]), dtype=int)
    for w in range(len(ctx["wins"])):
        m = wsel == w
        wn[w] = int(m.sum())
        if m.sum():
            wf[w] = ff[m].mean()
            wwf[w] = float((ff[m] > 0).mean() * 100.0)
    wcnt = int((wn >= 2).sum())
    wpos = int(((wn >= 2) & (wf > 0)).sum())
    qs = np.quantile(ff, [0.1, 0.25, 0.5, 0.75, 0.9])
    tr_sel = sel & ctx["tr"]
    te_sel = sel & ctx["te"]
    out = {
        "rows": n, "tokens": int(len(u)),
        "row_mean": float(yy.mean()), "row_win": float((yy > 0).mean() * 100.0),
        "row_med": float(np.median(yy)),
        "first_mean": float(ff.mean()), "first_win": float((ff > 0).mean() * 100.0),
        "first_med": float(np.median(ff)),
        "p10": float(qs[0]), "p25": float(qs[1]), "p75": float(qs[3]), "p90": float(qs[4]),
        "min": float(ff.min()), "max": float(ff.max()),
        "tok_mean": float(pd.Series(yy).groupby(tw[sel]).mean().mean()),
        "wpos": wpos, "wcnt": wcnt,
        "per_window": {
            ctx["wins"][w]: {
                "tokens": int(wn[w]),
                "first_mean": float(wf[w]) if wn[w] else None,
                "first_win": float(wwf[w]) if wn[w] else None,
            } for w in range(len(ctx["wins"])) if wn[w]
        },
        "train_rows": int(tr_sel.sum()), "train_tokens": int(len(np.unique(tw[tr_sel]))) if tr_sel.sum() else 0,
        "train_row_mean": float(y[tr_sel].mean()) if tr_sel.sum() else None,
        "train_row_win": float((y[tr_sel] > 0).mean() * 100.0) if tr_sel.sum() else None,
        "test_rows": int(te_sel.sum()), "test_tokens": int(len(np.unique(tw[te_sel]))) if te_sel.sum() else 0,
        "test_row_mean": float(y[te_sel].mean()) if te_sel.sum() else None,
        "test_row_win": float((y[te_sel] > 0).mean() * 100.0) if te_sel.sum() else None,
    }
    return out


def print_eval_row(name, desc, expr, st):
    if st is None:
        print(f"[{name}] {desc}: 0 rows", flush=True)
        return
    wins = st["per_window"]
    ws = " ".join(
        f"{w}:{v['tokens']}/{v['first_mean']:+.1f}%/{(v.get('first_win') or 0):.0f}%" for w, v in wins.items()
    )
    print(
        f"[{name}] {desc}\n"
        f"  expr: {expr}\n"
        f"  rows={st['rows']} tokens={st['tokens']} rowMean={st['row_mean']:+.2f}% rowWin={st['row_win']:.1f}% rowMed={st['row_med']:+.2f}%\n"
        f"  tokenFirst: mean={st['first_mean']:+.2f}% win={st['first_win']:.1f}% med={st['first_med']:+.2f}% "
        f"p10={st['p10']:+.1f}% p25={st['p25']:+.1f}% p75={st['p75']:+.1f}% p90={st['p90']:+.1f}% "
        f"tokMean={st['tok_mean']:+.2f}% wpos={st['wpos']}/{st['wcnt']}\n"
        f"  split: train rows={st['train_rows']} mean={st['train_row_mean']} win={st['train_row_win']} | "
        f"test rows={st['test_rows']} mean={st['test_row_mean']} win={st['test_row_win']}\n"
        f"  perWindow: {ws}",
        flush=True,
    )


def load_early_with_features(dirs, ta_min, ta_max, token_age_max, needed_keys=None, load_all_features=False):
    keys_ref = None
    X_parts = []
    metas = []
    for d in dirs:
        meta = json.load(open(os.path.join(d, "meta.json")))
        keys = meta["feature_keys"]
        if keys_ref is None:
            keys_ref = list(keys)
        else:
            assert keys_ref == list(keys), f"feature_keys mismatch in {d}"
        nr = int(meta["n_rows"]); nk = len(keys)
        raw = gzip.open(os.path.join(d, "features.f32.gz"), "rb").read()
        arr = np.frombuffer(raw, dtype=np.float32).reshape(nr, nk)
        del raw
        cols = list(keys) if load_all_features else sorted(set(["tokenAgeSec"] + list(needed_keys or [])) & set(keys))
        idx = [keys.index(k) for k in cols]
        sub = arr[:, idx].copy() if load_all_features else arr[:, idx].astype(np.float64, copy=True)
        del arr
        recs = []
        with gzip.open(os.path.join(d, "rows.jsonl.gz"), "rt") as f:
            for line in f:
                if not line.strip():
                    continue
                r = json.loads(line)
                recs.append((r.get("token"), r.get("platform"), r.get("token_type"),
                             r.get("tradable_age_sec"), r.get("pnl_pct"), r.get("hold_sec"),
                             r.get("exit_reason"), r.get("fire_ts_ms"), r.get("entry_price_usd")))
        df = pd.DataFrame(recs, columns=["token", "platform", "token_type", "tradable_age_sec",
                                         "pnl_pct", "hold_sec", "exit_reason", "fire_ts_ms", "entry_price_usd"])
        df["window"] = meta_window_name(d)
        ta = pd.to_numeric(df["tradable_age_sec"], errors="coerce").to_numpy(dtype=float)
        pn = pd.to_numeric(df["pnl_pct"], errors="coerce").to_numpy(dtype=float)
        age_col = cols.index("tokenAgeSec")
        token_age = sub[:, age_col]
        mask = np.isfinite(pn) & np.isfinite(ta) & (ta >= ta_min) & (ta < ta_max) & (token_age <= token_age_max)
        df = df.loc[mask].reset_index(drop=True)
        sub = sub[mask]
        if not load_all_features:
            for ci, k in enumerate(cols):
                df[k] = sub[:, ci].astype(np.float32)
        X_parts.append(sub)
        metas.append(df)
        print(f"loaded {meta_window_name(d)}: early rows={int(mask.sum())} tokens={df.token.nunique()}", flush=True)
        del sub, recs
    df = pd.concat(metas, ignore_index=True)
    X = np.concatenate(X_parts, axis=0) if X_parts else None
    del X_parts, metas
    if load_all_features:
        # also keep feature matrix + keys for fast full scan
        return X, df, keys_ref, cols
    return None, df, keys_ref, cols


def eval_mode(dirs, exprs, ta_min, ta_max, token_age_max, out_data, seed=42):
    parsed = []
    needed = {"tokenAgeSec"}
    for name, desc, expr in exprs:
        node = parse_expr(expr)
        ids = set()
        collect_identifiers(node, ids)
        parsed.append((name, desc, expr, node))
        needed |= ids
    _, df, _, _ = load_early_with_features(dirs, ta_min, ta_max, token_age_max, needed_keys=sorted(needed))
    df, _ = prepare_order(df)
    ctx = make_context(df, seed)
    env = {k: df[k].to_numpy(dtype=np.float64) for k in needed if k in df.columns}
    # tokenAgeSec is stored as feature value in df (load_with_features attached it)
    for name, desc, expr, node in parsed:
        try:
            sel = eval_node(node, env)
        except KeyError as ex:
            raise SystemExit(f"[{name}] unknown feature column: {ex}")
        st = first_stats(sel, ctx)
        print_eval_row(name, desc, expr, st)
        out_data.setdefault("reference_eval", {})[name] = {
            "description": desc, "expression": expr, "stats": st,
        }
    return out_data


# ---------------------------------------------------------------------------
# mining mode (ported T546)
# ---------------------------------------------------------------------------
def mine_mode(dirs, ta_min, ta_max, token_age_max, seed, pool_size, min_train_n, min_test_n, min_final_tokens, out_data):
    X, df, keys, _ = load_early_with_features(dirs, ta_min, ta_max, token_age_max, load_all_features=True)
    # sort rows by fire_ts for token-first metrics; X correspond to df order
    # load_early_with_features concatenated X aligned with df before sorting
    order = np.argsort(df["fire_ts_ms"].to_numpy(dtype=float))
    df = df.iloc[order].reset_index(drop=True)
    X = X[order]
    ctx = make_context(df, seed)
    y = ctx["y"]
    tr, te = ctx["tr"], ctx["te"]
    print(f"BASE rows={len(df)} tokens={df.token.nunique()} mean={float(y.mean()):+.3f}% split train/test={int(tr.sum())}/{int(te.sum())}", flush=True)
    QS = [.05, .1, .2, .3, .4, .5, .6, .7, .8, .9, .95]
    singles = []
    feat_ok = [i for i, k in enumerate(keys) if _feature_ok(k)]
    for j in feat_ok:
        k = keys[j]
        x = X[:, j].astype(np.float64)
        fin = np.isfinite(x)
        trf = fin & tr
        if int(trf.sum()) < max(min_train_n, 1500):
            continue
        vals = x[trf]
        if np.all(vals == vals[0]):
            continue
        for t in np.quantile(vals, QS):
            for op in ("ge", "le"):
                sel = fin & ((x >= t) if op == "ge" else (x <= t))
                ntr = int((sel & tr).sum())
                if ntr < min_train_n:
                    continue
                nte = int((sel & te).sum())
                if nte < min_test_n:
                    continue
                ytr = y[sel & tr]
                mtr = float(ytr.mean()); wtr = float((ytr > 0).mean())
                if mtr <= 0.5 or wtr < 0.44:
                    continue
                yte = y[sel & te]
                mte = float(yte.mean()); wte = float((yte > 0).mean())
                if mte <= 0.5 or wte < 0.44:
                    continue
                score = mtr + 3.0 * wtr + 0.2 * math.log10(max(ntr, 10) / 1000.0)
                singles.append(dict(score=score, k=k, op=op, t=float(t), ntr=ntr, nte=nte,
                                    mtr=mtr, wtr=wtr, mte=mte, wte=wte))
    singles.sort(key=lambda z: z["score"], reverse=True)
    pool = []
    featcnt = {}
    for s in singles:
        if featcnt.get(s["k"], 0) >= 1:
            continue
        pool.append(s); featcnt[s["k"]] = featcnt.get(s["k"], 0) + 1
        if len(pool) >= pool_size:
            break
    print(f"single conditions passing train/test: {len(singles)}; diverse pool: {len(pool)}", flush=True)
    singles_out = []
    print("\n== TOP single conditions (diverse pool) ==", flush=True)
    for s in pool[:25]:
        j = keys.index(s["k"]); x = X[:, j].astype(np.float64); fin = np.isfinite(x)
        sel = fin & ((x >= s["t"]) if s["op"] == "ge" else (x <= s["t"]))
        st = first_stats(sel, ctx)
        rec = {k: s[k] for k in ("k", "op", "t", "ntr", "nte", "mtr", "wtr", "mte", "wte", "score")}
        rec.update({"rows": st["rows"], "tokens": st["tokens"], "first_mean": st["first_mean"],
                    "first_win": st["first_win"], "first_med": st["first_med"], "wpos": st["wpos"], "wcnt": st["wcnt"]})
        singles_out.append(rec)
        print(f" {s['k']} {'>=' if s['op']=='ge' else '<='} {s['t']:.6g} | rows={st['rows']} tok={st['tokens']} "
              f"first={st['first_mean']:+.2f}% fwin={st['first_win']:.1f}% fmed={st['first_med']:+.2f}% "
              f"rowMean={st['row_mean']:+.2f}% wpos={st['wpos']}/{st['wcnt']} tr={s['mtr']:+.2f}%/{s['wtr']*100:.0f}% te={s['mte']:+.2f}%/{s['wte']*100:.0f}%", flush=True)
    out_data["singles_top"] = singles_out
    # masks aligned with sorted df/X
    pm = []
    for s in pool:
        j = keys.index(s["k"])
        x = X[:, j].astype(np.float64)
        fin = np.isfinite(x)
        pm.append(fin & ((x >= s["t"]) if s["op"] == "ge" else (x <= s["t"])))
    pm = np.asarray(pm)
    npools = len(pool)
    cands = []
    for i in range(npools):
        mi = pm[i]
        for j in range(i + 1, npools):
            if pool[i]["k"] == pool[j]["k"]:
                continue
            mij = mi & pm[j]
            ntr = int((mij & tr).sum())
            if ntr < 1200:
                continue
            nte = int((mij & te).sum())
            if nte < 250:
                continue
            ytr = y[mij & tr]; mtr = float(ytr.mean()); wtr = float((ytr > 0).mean())
            yte = y[mij & te]; mte = float(yte.mean()); wte = float((yte > 0).mean())
            if mtr < 1 or wtr < 0.45 or mte < 1 or wte < 0.45:
                continue
            for l in range(j + 1, npools):
                if pool[l]["k"] == pool[i]["k"] or pool[l]["k"] == pool[j]["k"]:
                    continue
                m3 = mij & pm[l]
                nt3 = int((m3 & tr).sum())
                if nt3 < 800:
                    continue
                ne3 = int((m3 & te).sum())
                if ne3 < 150:
                    continue
                yt = y[m3 & tr]; mt = float(yt.mean()); wt = float((yt > 0).mean())
                if mt < 1 or wt < 0.45:
                    continue
                ye = y[m3 & te]; me = float(ye.mean()); we = float((ye > 0).mean())
                if me < 1 or we < 0.45:
                    continue
                nall = int(m3.sum())
                score = min(mt, me) + 2 * min(wt, we) + 0.25 * math.log10(max(nall, 10) / 1000.0)
                cands.append((score, mt, wt, me, we, nt3, ne3, nall, (i, j, l), m3))
    print(f"raw pair/triple candidates: {len(cands)}", flush=True)
    cands.sort(key=lambda z: z[0], reverse=True)
    def expr_of(ids):
        return " AND ".join(
            f"{pool[q]['k']} {'>=' if pool[q]['op'] == 'ge' else '<='} {pool[q]['t']:.6g}" for q in ids
        )
    top = []
    seen = set()
    for c in cands:
        if len(top) >= 150:
            break
        ids = c[8]; key = tuple(sorted(ids))
        if key in seen:
            continue
        seen.add(key); top.append(c)
    for c in sorted(cands, key=lambda z: (z[3], z[0]), reverse=True)[:80]:
        ids = c[8]; key = tuple(sorted(ids))
        if key in seen:
            continue
        seen.add(key); top.append(c)
    final = []
    for c in top:
        score, mt, wt, me, we, nt, ne, nall, ids, mask = c
        st = first_stats(mask, ctx)
        if st["tokens"] < min_final_tokens:
            continue
        final.append((st["first_mean"], st["tok_mean"], st["first_win"], st["wpos"], st["wcnt"],
                      st["tokens"], st["rows"], st["row_mean"], st["row_win"], mt, me, wt, we, ids, st))
    print(f"finalists: {len(final)}", flush=True)
    def final_rec(z):
        first, tm, fwin, wpos, wcnt, tk, rows, rmean, rwin, mt, me, wt, we, ids, st = z
        return {"expr": expr_of(ids), "first": first, "fwin": fwin, "fmed": st["first_med"],
                "tokmean": tm, "rows": rows, "tokens": tk, "rowmean": rmean, "rowwin": rwin,
                "wpos": wpos, "wcnt": wcnt, "train_row_mean": mt, "train_row_win": wt * 100.0,
                "test_row_mean": me, "test_row_win": we * 100.0}
    finals_sorted = sorted(final, key=lambda z: z[0], reverse=True)
    print("\n== TOP finalists by first-frame mean ==", flush=True)
    for z in finals_sorted[:40]:
        first, tm, fwin, wpos, wcnt, tk, rows, rmean, rwin, mt, me, wt, we, ids, st = z
        e = expr_of(ids)
        print(f" first={first:+.2f}% fwin={fwin:.0f}% fmed={st['first_med']:+.2f}% tokMean={tm:+.2f}% wpos={wpos}/{wcnt} "
              f"tok={tk} rows={rows} rm={rmean:+.2f}% rw={rwin:.0f}% tr={mt:+.2f}%/{wt*100:.0f}% te={me:+.2f}%/{we*100:.0f}% | {e}", flush=True)
    robust_sorted = sorted(final, key=lambda z: (min(z[0], z[1]) + 2 * z[2] / 100 + 0.2 * z[6] / 100), reverse=True)
    print("\n== TOP finalists by robust score ==", flush=True)
    for z in robust_sorted[:30]:
        first, tm, fwin, wpos, wcnt, tk, rows, rmean, rwin, mt, me, wt, we, ids, st = z
        e = expr_of(ids)
        print(f" first={first:+.2f}% fwin={fwin:.0f}% fmed={st['first_med']:+.2f}% tokMean={tm:+.2f}% wpos={wpos}/{wcnt} "
              f"tok={tk} rows={rows} rm={rmean:+.2f}% rw={rwin:.0f}% tr={mt:+.2f}%/{wt*100:.0f}% te={me:+.2f}%/{we*100:.0f}% | {e}", flush=True)
    out_data["mining"] = {
        "base": {"rows": int(len(df)), "tokens": int(df.token.nunique()), "mean": float(y.mean())},
        "single_pool": [{k: s[k] for k in ("k", "op", "t", "mtr", "wtr", "mte", "wte", "ntr", "nte")} for s in pool],
        "finalists": [final_rec(z) for z in finals_sorted],
        "finalists_by_robust": [final_rec(z) for z in robust_sorted[:60]],
    }
    return out_data


def main():
    ap = argparse.ArgumentParser(description="早期买点 ML 流程复现工具（eval / mine）")
    ap.add_argument("--dir", action="append", required=True, help="ml-dataset 目录（可重复；建议按 8 窗顺序传入）")
    ap.add_argument("--mode", choices=["eval", "mine", "both"], default="both")
    ap.add_argument("--out", default=None, help="结果 JSON 输出路径")
    ap.add_argument("--ta-min", type=float, default=0.0)
    ap.add_argument("--ta-max", type=float, default=12.0)
    ap.add_argument("--token-age-max", type=float, default=60.0)
    ap.add_argument("--expr-file", default=None, help="表达式文件：每行 name=expr 或 name|description|expr")
    ap.add_argument("--expr", action="append", default=[], help="额外表达式 name=expr")
    ap.add_argument("--no-reference", action="store_true", help="eval 模式不评估内置 7 条参考表达式")
    ap.add_argument("--seed", type=int, default=42, help="token 哈希切分 seed（默认 42，与原流程一致）")
    ap.add_argument("--top-single", type=int, default=45, help="mine 模式候选单因子池大小")
    ap.add_argument("--min-train-n", type=int, default=1500)
    ap.add_argument("--min-test-n", type=int, default=300)
    ap.add_argument("--min-final-tokens", type=int, default=80)
    a = ap.parse_args()
    dirs = []
    for d in a.dir:
        dirs.extend([x for x in d.split(",") if x])
    out_data = {
        "tool": "ml_early_explore.py",
        "seed": a.seed,
        "dirs": dirs,
        "early_filter": {"ta_min": a.ta_min, "ta_max": a.ta_max, "token_age_max": a.token_age_max},
    }
    if a.mode in ("eval", "both"):
        exprs = []
        if not a.no_reference:
            exprs.extend(REFERENCE_EXPRS)
        if a.expr_file:
            for line in open(a.expr_file):
                line = line.strip()
                if not line or line.startswith("#"):
                    continue
                if "|" in line:
                    parts = line.split("|", 2)
                    if len(parts) == 3:
                        exprs.append((parts[0].strip(), parts[1].strip(), parts[2].strip()))
                    else:
                        exprs.append((parts[0].strip(), "", parts[1].strip()))
                else:
                    nm, ex = line.split("=", 1)
                    exprs.append((nm.strip(), "", ex.strip()))
        for e in a.expr:
            if "=" not in e:
                raise SystemExit(f"--expr 须为 name=expression: {e}")
            nm, ex = e.split("=", 1)
            exprs.append((nm.strip(), "", ex.strip()))
        print(f"\n===== EARLY EVAL (ta in [{a.ta_min},{a.ta_max}), tokenAgeSec <= {a.token_age_max}) =====", flush=True)
        eval_mode(dirs, exprs, a.ta_min, a.ta_max, a.token_age_max, out_data, seed=a.seed)
    if a.mode in ("mine", "both"):
        print(f"\n===== EARLY MINE (seed={a.seed}, top_single={a.top_single}) =====", flush=True)
        mine_mode(dirs, a.ta_min, a.ta_max, a.token_age_max, a.seed, a.top_single,
                  a.min_train_n, a.min_test_n, a.min_final_tokens, out_data)
    if a.out:
        os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
        json.dump(out_data, open(a.out, "w"), ensure_ascii=False, indent=1)
        print(f"\nwrote {a.out}", flush=True)


if __name__ == "__main__":
    main()
