#!/usr/bin/env python3
"""早期买入点 XGBoost 模型实验（训练/测试按窗口隔离）。

训练数据：8 窗 v54 ml-dataset（g01/g02/g03/w3/w2/w1/w0/wp1）早期子集
  (ta_min <= tradable_age_sec < ta_max AND tokenAgeSec <= token_age_max)。
测试数据：其它窗口 ml-dataset（同口径早期子集，由 v54 卖腿标签包生成）。
流程：
  1. 训练集特征清洗 + 剔除绝对价/时间/市场截面键；
  2. token 分组 K 折 OOF（每折 token 等权 + target clip），平均 gain 选 top-K 特征；
  3. 对每个 top-K 子集做 OOF + 全训练集重训 → 测试窗口预测；
  4. 阈值扫描：按阈值在每 token 首个命中帧买入（maxExecutions=1 近似），
     比较 OOF 与测试窗口的票数/均值/中位/胜率/逐窗；
  5. 同口径评估 7 条规则表达式（E-A~E-F + C6）及并集作为对照。
纯只读离线研究，不写 DB、不改策略/实盘。
"""
import argparse
import gzip
import hashlib
import json
import os
import sys

import numpy as np
import pandas as pd

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ml_early_explore as mee  # noqa: E402

try:
    import xgboost as xgb
except Exception as e:  # pragma: no cover
    raise SystemExit(f"xgboost import failed: {e}")

ABS_EXCLUDE = {
    "buyExecutedPriceBnb", "buyPrice", "buyPriceBnb", "collectionPrice",
    "currentPrice", "currentPriceBnb", "firstPrice", "firstPriceBnb",
    "highestPrice", "highestPriceSinceLastBuy", "highestPriceTimestamp",
    "launchPrice", "fdv", "tradableAgeSec",
    "mmShapeBrokenSec", "mmShapeBrokenStrictSec",
}
ROW_COLS = ["token", "platform", "fire_ts_ms", "block_number", "token_type",
            "tradable_age_sec", "entry_price_usd", "exit_reason", "hold_sec", "pnl_pct"]


def window_name(d):
    meta = json.load(open(os.path.join(d, "meta.json")))
    return meta.get("window") or os.path.basename(os.path.normpath(d))


def load_early(dirs, ref_keys=None, ta_min=0.0, ta_max=12.0, token_age_max=60.0, label="", ta_filter=True):
    Xs, dfs = [], []
    keys_out = list(ref_keys) if ref_keys is not None else None
    for d in dirs:
        meta = json.load(open(os.path.join(d, "meta.json")))
        keys = meta["feature_keys"]
        nr = int(meta["n_rows"])
        nk = len(keys)
        win = meta.get("window") or os.path.basename(os.path.normpath(d))
        recs = []
        with gzip.open(os.path.join(d, "rows.jsonl.gz"), "rt") as f:
            for line in f:
                if not line.strip():
                    continue
                r = json.loads(line)
                recs.append([r.get(c) for c in ROW_COLS])
        df = pd.DataFrame(recs, columns=ROW_COLS)
        df["window"] = win
        df["_row"] = np.arange(nr)
        ta = pd.to_numeric(df["tradable_age_sec"], errors="coerce").to_numpy(dtype=np.float64)
        pn = pd.to_numeric(df["pnl_pct"], errors="coerce").to_numpy(dtype=np.float64)
        raw = gzip.open(os.path.join(d, "features.f32.gz"), "rb").read()
        arr = np.frombuffer(raw, dtype=np.float32).reshape(nr, nk)
        del raw
        age_i = keys.index("tokenAgeSec") if "tokenAgeSec" in keys else None
        age_arr = arr[:, age_i] if age_i is not None else np.full(nr, np.nan, dtype=np.float32)
        mask = np.isfinite(pn) & np.isfinite(age_arr) & (age_arr <= token_age_max)
        if ta_filter:
            mask = mask & np.isfinite(ta) & (ta >= ta_min) & (ta < ta_max)
        sel = np.where(mask)[0]
        if keys_out is None:
            keys_out = list(keys)
            Xsel = arr[sel].copy()
        else:
            missing = [k for k in keys_out if k not in keys]
            if missing and d == dirs[0]:
                print(f"[{label}] WARN missing {len(missing)} ref keys in {d}: {missing[:8]}", flush=True)
            local = [keys.index(k) if k in keys else -1 for k in keys_out]
            Xsel = np.empty((len(sel), len(keys_out)), dtype=np.float32)
            Xsel.fill(np.nan)
            for j, li in enumerate(local):
                if li >= 0:
                    Xsel[:, j] = arr[sel, li]
        df = df.loc[mask].reset_index(drop=True)
        Xs.append(Xsel)
        dfs.append(df)
        print(f"[{label}] loaded {win}: rows={len(sel)} tokens={df.token.nunique()} "
              f"features={nk} ref={len(keys_out)}", flush=True)
        del arr, age_arr, recs
    df = pd.concat(dfs, ignore_index=True)
    X = np.concatenate(Xs, axis=0)
    del Xs, dfs
    df["uid"] = df["window"].astype(str) + "|" + df["token"].astype(str).str.lower()
    df["token_l"] = df["token"].astype(str).str.lower()
    return X, df, keys_out


def clean_features(X, keys):
    keep_idx, keep, dropped = [], [], {}
    n = X.shape[0]
    for i, k in enumerate(keys):
        if k in ABS_EXCLUDE:
            dropped[k] = "abs_price_time"; continue
        if k.startswith("market") and k != "marketCap":
            dropped[k] = "market_cross_section"; continue
        col = X[:, i]
        fin = np.isfinite(col)
        nfin = int(fin.sum())
        if nfin < n * 0.005:
            dropped[k] = "missing>99.5%"; continue
        if nfin > 0:
            v = col[fin]
            if np.all(v == v[0]):
                dropped[k] = "constant"; continue
        keep_idx.append(i); keep.append(k)
    Xc = np.ascontiguousarray(X[:, keep_idx], dtype=np.float32)
    return Xc, keep, dropped


def balance_weights(uids):
    s = pd.Series(uids)
    cnt = s.value_counts()
    w = np.array([1.0 / cnt[u] for u in uids], dtype=np.float64)
    w *= len(w) / w.sum()
    return w


def fold_ids_for(uids, folds, seed):
    hmap = {u: int(hashlib.sha1(f"{seed}:{u}".encode()).hexdigest()[:8], 16) % folds for u in set(uids)}
    return np.array([hmap[u] for u in uids], dtype=int)


def xgb_params(args):
    return {
        "objective": "reg:squarederror", "eval_metric": "rmse",
        "eta": 0.05, "max_depth": args.max_depth, "min_child_weight": 30,
        "subsample": 0.8, "colsample_bytree": 0.7, "reg_lambda": 5.0,
        "tree_method": "hist", "nthread": args.nthread,
    }


def fit_oof(X, y, uid, names, folds, fids, params, args, tag):
    oof = np.full(len(y), np.nan)
    best_iters = []
    gain = {k: 0.0 for k in names}
    for f in range(folds):
        tr = fids != f
        va = fids == f
        wtr = balance_weights(uid[tr])
        wva = balance_weights(uid[va])
        dtr = xgb.DMatrix(np.ascontiguousarray(X[tr]), label=np.clip(y[tr], -args.clip, args.clip),
                          weight=wtr, feature_names=names)
        dva = xgb.DMatrix(np.ascontiguousarray(X[va]), label=y[va], weight=wva, feature_names=names)
        bst = xgb.train(params, dtr, num_boost_round=args.rounds, evals=[(dva, "valid")],
                        early_stopping_rounds=100, verbose_eval=False)
        bi = int(bst.best_iteration)
        best_iters.append(bi)
        oof[va] = bst.predict(dva, iteration_range=(0, bi + 1))
        for k, v in bst.get_score(importance_type="gain").items():
            if k in gain:
                gain[k] += float(v)
        del dtr, dva
        print(f"  [{tag}] fold {f+1}/{folds}: best_iter={bi} val_pred_mean={oof[va].mean():+.3f}", flush=True)
    return oof, best_iters, gain


def train_full_predict(Xtr, ytr, uid_tr, Xte, names, rounds, params, args):
    w = balance_weights(uid_tr)
    dtr = xgb.DMatrix(np.ascontiguousarray(Xtr), label=np.clip(ytr, -args.clip, args.clip),
                      weight=w, feature_names=names)
    bst = xgb.train(params, dtr, num_boost_round=max(1, int(rounds)), verbose_eval=False)
    dte = xgb.DMatrix(np.ascontiguousarray(Xte), feature_names=names)
    pred = bst.predict(dte)
    return pred, bst


def first_stats(df, mask):
    idx = np.where(mask)[0]
    if len(idx) == 0:
        return {"n_tokens": 0, "n_frames": 0, "mean": None, "median": None, "win": None,
                "p25": None, "p75": None, "sum": 0.0, "per_window": {}}
    sub = df.iloc[idx][["uid", "window", "fire_ts_ms", "block_number", "pnl_pct", "_row"]].copy()
    sub["_idx"] = idx
    sub = sub.sort_values(["uid", "fire_ts_ms", "block_number", "_row"], kind="mergesort")
    first = sub.groupby("uid", sort=False).head(1)
    y = first.pnl_pct.to_numpy(dtype=float)
    per = {}
    for w, g in first.groupby("window"):
        yy = g.pnl_pct.to_numpy(dtype=float)
        per[str(w)] = {"tokens": int(len(yy)), "mean": float(yy.mean()),
                       "win": float((yy > 0).mean()), "sum": float(yy.sum()),
                       "median": float(np.median(yy))}
    return {
        "n_tokens": int(len(y)), "n_frames_selected": int(len(idx)),
        "mean": float(y.mean()), "median": float(np.median(y)),
        "win": float((y > 0).mean()),
        "p25": float(np.percentile(y, 25)), "p75": float(np.percentile(y, 75)),
        "sum": float(y.sum()), "per_window": per,
    }


def fmt_stats(s):
    if not s["n_tokens"]:
        return "tokens=0"
    return (f"tokens={s['n_tokens']} mean={s['mean']:+.2f}% med={s['median']:+.2f}% "
            f"win={s['win']*100:.1f}% p25={s['p25']:+.1f}% sum={s['sum']:+.1f} "
            f"wpos={sum(1 for v in s['per_window'].values() if v['sum']>0)}/{len(s['per_window'])}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--train-dir", action="append", required=True)
    ap.add_argument("--test-dir", action="append", default=[])
    ap.add_argument("--out", default=None)
    ap.add_argument("--ta-min", type=float, default=0.0)
    ap.add_argument("--ta-max", type=float, default=12.0)
    ap.add_argument("--token-age-max", type=float, default=60.0)
    ap.add_argument("--no-ta-filter", action="store_true",
                    help="只按 tokenAgeSec<=token_age_max 过滤，不要求 tradable_age_sec 区间")
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--folds", type=int, default=4)
    ap.add_argument("--rounds", type=int, default=3000)
    ap.add_argument("--max-depth", type=int, default=6)
    ap.add_argument("--nthread", type=int, default=4)
    ap.add_argument("--clip", type=float, default=50.0)
    ap.add_argument("--feature-counts", default="20,40,80,150,0",
                    help="comma top-K by gain; 0=all kept features")
    ap.add_argument("--threshold-quantiles", default="0.5,0.6,0.7,0.8,0.85,0.9,0.95")
    a = ap.parse_args()

    train_dirs = []
    for d in a.train_dir:
        train_dirs.extend([x for x in d.split(",") if x])
    test_dirs = []
    for d in a.test_dir:
        test_dirs.extend([x for x in d.split(",") if x])

    ta_filter = not a.no_ta_filter
    Xtr_raw, dtr, keys = load_early(train_dirs, ref_keys=None,
                                    ta_min=a.ta_min, ta_max=a.ta_max,
                                    token_age_max=a.token_age_max, label="train",
                                    ta_filter=ta_filter)
    ytr = dtr.pnl_pct.to_numpy(dtype=np.float64)
    uid_tr = dtr.uid.to_numpy()
    print(f"train early rows={len(dtr)} tokens={len(set(uid_tr))} features={len(keys)}", flush=True)

    Xte_raw = dte = None
    if test_dirs:
        Xte_raw, dte, _ = load_early(test_dirs, ref_keys=keys,
                                     ta_min=a.ta_min, ta_max=a.ta_max,
                                     token_age_max=a.token_age_max, label="test",
                                     ta_filter=ta_filter)
        print(f"test early rows={len(dte)} tokens={dte.uid.nunique()} windows={sorted(dte.window.unique().tolist())}", flush=True)
        overlap = set(dtr.token_l.unique()) & set(dte.token_l.unique())
        print(f"train/test token overlap={len(overlap)}", flush=True)

    Xtr, keep, dropped = clean_features(Xtr_raw, keys)
    print(f"cleaned features kept={len(keep)} dropped={len(dropped)}", flush=True)
    # For test subset, keep columns are in training feature order (already aligned)
    del Xtr_raw

    params = xgb_params(a)
    fids = fold_ids_for(uid_tr, a.folds, a.seed)
    qs = [float(x) for x in a.threshold_quantiles.split(",") if x.strip()]
    k_list = []
    for s in a.feature_counts.split(","):
        k = int(s)
        k_list.append(k if k > 0 else len(keep))

    res = {
        "args": vars(a), "train_windows": sorted(dtr.window.unique().tolist()),
        "test_windows": sorted(dte.window.unique().tolist()) if dte is not None else [],
        "train_rows": int(len(dtr)), "train_tokens": int(dtr.uid.nunique()),
        "test_rows": int(len(dte)) if dte is not None else 0,
        "test_tokens": int(dte.uid.nunique()) if dte is not None else 0,
        "n_features_clean": len(keep), "dropped_features": dropped,
        "models": {}, "rules": {},
    }

    # baseline first frame on train/test
    base_train = first_stats(dtr, np.ones(len(dtr), dtype=bool))
    base_test = first_stats(dte, np.ones(len(dte), dtype=bool)) if dte is not None else None
    print(f"\n[baseline first frame] train: {fmt_stats(base_train)}", flush=True)
    if base_test is not None:
        print(f"[baseline first frame] test : {fmt_stats(base_test)}", flush=True)
    res["baseline"] = {"train": base_train, "test": base_test}

    # all-features OOF first (gives gain ranks + baseline model)
    all_names = keep
    print(f"\n=== OOF all features ({len(all_names)}) ===", flush=True)
    oof_all, bi_all, gain_all = fit_oof(Xtr, ytr, uid_tr, all_names, a.folds, fids, params, a, "all")
    ranked = sorted(gain_all.items(), key=lambda kv: -kv[1])
    res["top_gain"] = [{"key": k, "gain": float(v)} for k, v in ranked[:60]]

    seen_k = {}
    for k in k_list:
        if k in seen_k:
            continue
        seen_k[k] = True
        if k == len(keep):
            names = all_names
            oof, bis, gain = oof_all, bi_all, gain_all
        else:
            names = [x[0] for x in ranked[:k]]
            idx = [keep.index(x) for x in names]
            Xk = np.ascontiguousarray(Xtr[:, idx])
            print(f"\n=== OOF top{k} features ===", flush=True)
            oof, bis, gain = fit_oof(Xk, ytr, uid_tr, names, a.folds, fids, params, a, f"top{k}")
            del Xk
        # final full model
        if k == len(keep):
            Xk_tr = Xtr
        else:
            idx = [keep.index(x) for x in names]
            Xk_tr = np.ascontiguousarray(Xtr[:, idx])
        n_rounds = int(np.median(bis)) + 1
        pred_te = None
        if dte is not None:
            if k == len(keep):
                Xk_te = None  # derive from Xte_raw projection below
                # keep columns map: Xte_raw columns are in 'keys' order; clean indices are in Xtr
                # We need actual raw indices for keep; recompute via clean mapping
            # Build test matrix from raw test features using keep index mapping
            # (keep_idx corresponds to positions in keys)
            keep_idx_full = [keys.index(x) for x in keep]
            if k == len(keep):
                Xk_te = np.ascontiguousarray(Xte_raw[:, keep_idx_full])
            else:
                sub_idx = [keep.index(x) for x in names]
                raw_idx = [keep_idx_full[i] for i in sub_idx]
                Xk_te = np.ascontiguousarray(Xte_raw[:, raw_idx])
            pred_te, _ = train_full_predict(Xk_tr, ytr, uid_tr, Xk_te, names, n_rounds, params, a)
            del Xk_te
        if k != len(keep):
            del Xk_tr
        entry = {
            "k": int(k), "features": names, "best_iters": bis,
            "n_rounds_full": n_rounds,
            "oof_pred": oof, "test_pred": pred_te,
        }
        res["models"][str(k)] = entry
        print(f"\n--- top{k} ({len(names)} features), full_rounds={n_rounds} ---", flush=True)
        # OOF threshold sweep + test
        thresholds = []
        for q in qs:
            thr = float(np.quantile(oof, q))
            s_oof = first_stats(dtr, oof >= thr)
            s_te = first_stats(dte, pred_te >= thr) if dte is not None else None
            thresholds.append({"q": q, "thr": thr, "oof": s_oof, "test": s_te})
            print(f"  q>{q:.2f} thr={thr:+.3f} | OOF {fmt_stats(s_oof)}", flush=True)
            if s_te is not None:
                print(f"                  test {fmt_stats(s_te)}", flush=True)
        entry["thresholds"] = thresholds
        del entry["oof_pred"], entry["test_pred"]

    # ---- rule expressions on test (and train) ----
    def eval_rules(dfin, Xraw, key_names, tag):
        kidx = {k: i for i, k in enumerate(key_names)}
        env_cache = {}
        def env_for(node):
            ids = set(); mee.collect_identifiers(node, ids)
            env = {}
            for k in ids:
                if k not in kidx:
                    raise KeyError(f"rule feature missing: {k}")
                if k not in env_cache:
                    env_cache[k] = Xraw[:, kidx[k]].astype(np.float64)
                env[k] = env_cache[k]
            return env
        parsed = []
        for name, desc, expr in mee.REFERENCE_EXPRS:
            node = mee.parse_expr(expr)
            parsed.append((name, expr, node, env_for(node)))
        out = {}
        for name, expr, node, env in parsed:
            mask = mee.eval_node(node, env)
            out[name] = first_stats(dfin, mask)
            print(f"  rule {name}: {fmt_stats(out[name])}", flush=True)
        union = np.zeros(len(dfin), dtype=bool)
        for _, _, node, env in parsed:
            union |= mee.eval_node(node, env)
        out["union"] = first_stats(dfin, union)
        print(f"  rule UNION: {fmt_stats(out['union'])}", flush=True)
        return out

    if dte is not None:
        print("\n=== rules test (out-of-window) ===", flush=True)
        res["rules"]["test"] = eval_rules(dte, Xte_raw, keys, "test")

    # strip heavy arrays then write json
    if a.out:
        json.dump(res, open(a.out, "w"), indent=1, ensure_ascii=False,
                  default=lambda o: float(o) if hasattr(o, "item") else str(o))
        print(f"\nwritten {a.out}", flush=True)


if __name__ == "__main__":
    main()
