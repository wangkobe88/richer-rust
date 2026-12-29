#!/usr/bin/env python3
"""XGBoost evaluation on `richer-cli ml-dataset` output (one or more windows).

Reads meta.json + rows.jsonl.gz + features.f32.gz from one or more dataset dirs,
filters/cleans features, builds a token-grouped split (pooled random / time /
explicit window holdout), trains XGBoost regressor (pnl_pct) and binary classifier
(pnl>0), prints IC / decile / top-return / within-token timing metrics + feature
importance + optional real-signal scoring and top-candidate export.

Usage:
  python3 scripts/analysis/ml_dataset_xgb.py --dir <dir1> --dir <dir2> ...
      [--signals <signals.json>] [--out res.json] [--save-preds preds.npz]
      [--top-candidates top.json]
"""
import argparse, gzip, hashlib, json, os
import numpy as np
import pandas as pd
import xgboost as xgb

ABS_EXCLUDE = {
    "buyExecutedPriceBnb", "buyPrice", "buyPriceBnb", "collectionPrice",
    "currentPrice", "currentPriceBnb", "firstPrice", "firstPriceBnb",
    "highestPrice", "highestPriceSinceLastBuy", "highestPriceTimestamp",
    "launchPrice", "fdv",
    # stateful build-schedule dependent keys (not reproducible at live fire frame);
    # v54 sell legs do not reference them
    "mmShapeBrokenSec", "mmShapeBrokenStrictSec",
}
ROW_COLS = ["token", "platform", "fire_ts_ms", "block_number", "token_type",
            "tradable_age_sec", "entry_price_usd", "exit_reason", "hold_sec", "pnl_pct"]


def load_datasets(dirs):
    keys_ref = None
    metas = []
    total_rows = 0
    for d in dirs:
        meta = json.load(open(os.path.join(d, "meta.json")))
        keys = meta["feature_keys"]
        if keys_ref is None:
            keys_ref = list(keys)
        else:
            assert keys_ref == list(keys), f"feature_keys mismatch in {d}"
        metas.append(meta)
        total_rows += int(meta["n_rows"])
    nk = len(keys_ref)
    feat = np.empty((total_rows, nk), dtype=np.float32)
    frames = []
    off = 0
    for d, meta in zip(dirs, metas):
        nr = int(meta["n_rows"])
        raw = gzip.open(os.path.join(d, "features.f32.gz"), "rb").read()
        arr = np.frombuffer(raw, dtype=np.float32)
        assert arr.size == nr * nk, (d, arr.size, nr * nk)
        feat[off:off + nr] = arr.reshape(nr, nk)
        del arr, raw
        win = meta.get("window") or os.path.basename(os.path.normpath(d))
        recs = []
        with gzip.open(os.path.join(d, "rows.jsonl.gz"), "rt") as f:
            for line in f:
                if not line.strip():
                    continue
                r = json.loads(line)
                rec = {c: r.get(c) for c in ROW_COLS}
                rec["_window"] = win
                recs.append(rec)
        assert len(recs) == nr, (d, len(recs), nr)
        frames.append(pd.DataFrame(recs))
        print(f"loaded {d}: rows={nr} tokens={frames[-1].token.nunique()} window={win}")
        off += nr
    df = pd.concat(frames, ignore_index=True) if len(frames) > 1 else frames[0]
    del frames
    return keys_ref, feat, df, metas


def feature_clean_array(feat, keys):
    keep_idx = []; keep = []; dropped = {}
    n = feat.shape[0]
    for i, k in enumerate(keys):
        if k.startswith("market") and k != "marketCap":
            dropped[k] = "market_cross_section"; continue
        if k in ABS_EXCLUDE:
            dropped[k] = "abs_price_time"; continue
        col = feat[:, i]
        fin = np.isfinite(col)
        nfin = int(fin.sum())
        if nfin < n * 0.005:
            dropped[k] = "missing>99.5%"; continue
        if nfin > 0:
            vals = col[fin]
            if np.all(vals == vals[0]):
                dropped[k] = "constant"; continue
        keep_idx.append(i); keep.append(k)
    Xc = np.ascontiguousarray(feat[:, keep_idx], dtype=np.float32)
    return Xc, keep, dropped


def read_rows(dirs):
    keys_ref = None
    metas = []
    frames = []
    for d in dirs:
        meta = json.load(open(os.path.join(d, "meta.json")))
        keys = meta["feature_keys"]
        if keys_ref is None:
            keys_ref = list(keys)
        else:
            assert keys_ref == list(keys), f"feature_keys mismatch in {d}"
        metas.append(meta)
        win = meta.get("window") or os.path.basename(os.path.normpath(d))
        recs = []
        with gzip.open(os.path.join(d, "rows.jsonl.gz"), "rt") as f:
            for line in f:
                if not line.strip():
                    continue
                r = json.loads(line)
                rec = {c: r.get(c) for c in ROW_COLS}
                rec["_window"] = win
                recs.append(rec)
        frames.append(pd.DataFrame(recs))
        print(f"rows loaded {d}: rows={len(recs)} window={win}", flush=True)
    df = pd.concat(frames, ignore_index=True) if len(frames) > 1 else frames[0]
    del frames
    return keys_ref, df, metas


def stream_keep_features(dirs, keys, dir_masks):
    nk = len(keys)
    total = int(sum(int(m.sum()) for m in dir_masks))
    nfin = np.zeros(nk, dtype=np.int64)
    vmin = np.full(nk, np.inf, dtype=np.float64)
    vmax = np.full(nk, -np.inf, dtype=np.float64)
    for d, meta, mask in zip(dirs, [json.load(open(os.path.join(x, "meta.json"))) for x in dirs], dir_masks):
        nr = int(meta["n_rows"])
        raw = gzip.open(os.path.join(d, "features.f32.gz"), "rb").read()
        arr = np.frombuffer(raw, dtype=np.float32).reshape(nr, nk)
        arr_p = arr[mask]
        del arr, raw
        fin = np.isfinite(arr_p)
        cnt = fin.sum(axis=0)
        nfin += cnt
        mn = np.fmin.reduce(arr_p, axis=0)
        mx = np.fmax.reduce(arr_p, axis=0)
        has = cnt > 0
        vmin[has] = np.minimum(vmin[has], mn[has].astype(np.float64))
        vmax[has] = np.maximum(vmax[has], mx[has].astype(np.float64))
        del arr_p, fin, mn, mx
        print(f"stats scanned {os.path.basename(os.path.normpath(d))}", flush=True)
    keep_idx = []; keep = []; dropped = {}
    for i, k in enumerate(keys):
        if k.startswith("market") and k != "marketCap":
            dropped[k] = "market_cross_section"; continue
        if k in ABS_EXCLUDE:
            dropped[k] = "abs_price_time"; continue
        if nfin[i] < total * 0.005:
            dropped[k] = "missing>99.5%"; continue
        if nfin[i] > 0 and vmin[i] == vmax[i]:
            dropped[k] = "constant"; continue
        keep_idx.append(i); keep.append(k)
    return keep_idx, keep, dropped


def load_priced_features(dirs, keys, keep_idx, dir_masks):
    total = int(sum(int(m.sum()) for m in dir_masks))
    nkeep = len(keep_idx)
    Xc = np.empty((total, nkeep), dtype=np.float32)
    off = 0
    for d, mask in zip(dirs, dir_masks):
        meta = json.load(open(os.path.join(d, "meta.json")))
        nr = int(meta["n_rows"])
        raw = gzip.open(os.path.join(d, "features.f32.gz"), "rb").read()
        arr = np.frombuffer(raw, dtype=np.float32).reshape(nr, len(meta["feature_keys"]))
        arr_p = arr[mask]
        del arr, raw
        n = arr_p.shape[0]
        chunk = 200000
        for st in range(0, n, chunk):
            en = min(n, st + chunk)
            Xc[off + st:off + en, :] = arr_p[st:en, keep_idx]
        off += n
        del arr_p
        print(f"features loaded {os.path.basename(os.path.normpath(d))} rows={n}", flush=True)
    assert off == total, (off, total)
    return Xc


def within_token_stats(y, pred, tok, min_rows=10):
    df = pd.DataFrame({"tok": tok, "y": y, "pred": pred})
    w_ics = []; up20 = []; up10 = []; up5 = []
    for _, g in df.groupby("tok"):
        if len(g) < min_rows:
            continue
        yy = g.y.to_numpy(); pp = g.pred.to_numpy()
        if np.ptp(pp) > 1e-9 and np.ptp(yy) > 1e-9:
            c = float(pd.Series(pp).corr(pd.Series(yy), method="spearman"))
            if np.isfinite(c):
                w_ics.append(c)
        o = np.argsort(-pp); m = len(o)
        for pct, arr in [(0.20, up20), (0.10, up10), (0.05, up5)]:
            k = max(1, int(m * pct))
            arr.append(float(yy[o[:k]].mean() - yy.mean()))
    return w_ics, up20, up10, up5


def eval_pred(name, y, pred, tok):
    order = np.argsort(-pred)
    n = len(y)
    ic_s = float(pd.Series(pred).corr(pd.Series(y), method="spearman"))
    ic_p = float(np.corrcoef(pred, y)[0, 1]) if np.std(pred) > 0 else float("nan")
    rmse = float(np.sqrt(np.mean((pred - y) ** 2)))
    mae = float(np.mean(np.abs(pred - y)))
    base_mean = float(np.mean(y)); base_win = float((y > 0).mean())
    df = pd.DataFrame({"tok": tok, "y": y, "pred": pred})
    per_tok = df.groupby("tok").y.mean()
    print(f"\n=== {name} (n={n}, tokens={df.tok.nunique()}) ===")
    print(f"IC spearman={ic_s:.4f} pearson={ic_p:.4f} RMSE={rmse:.3f} MAE={mae:.3f} | base mean={base_mean:.4f}% win={base_win:.3f} | equal-token mean={per_tok.mean():.3f}%")
    w_ics, up20, up10, up5 = within_token_stats(y, pred, tok)
    ic_mean = float(np.mean(w_ics)) if w_ics else float("nan")
    ic_med = float(np.median(w_ics)) if w_ics else float("nan")
    gtok = df.groupby("tok").agg(y=("y", "mean"), pred=("pred", "mean"), win=("y", lambda s: (s > 0).mean()), n=("y", "size"))
    tok_ic = float(gtok["pred"].corr(gtok["y"], method="spearman")) if len(gtok) > 2 and gtok["pred"].nunique() > 1 else float("nan")
    tq_arr = pd.qcut(gtok["pred"], 4, labels=False, duplicates="drop").to_numpy()
    gy = gtok.y.to_numpy(); gw = gtok.win.to_numpy()
    tq_stats = [(int((tq_arr == i).sum()), float(gy[tq_arr == i].mean()), float(gw[tq_arr == i].mean()))
                for i in sorted(pd.unique(tq_arr[pd.notna(tq_arr)]))]
    up20_pos = float(np.mean(np.array(up20) > 0)) if up20 else float("nan")
    up20_t = float(np.mean(up20) / (np.std(up20, ddof=1) / np.sqrt(len(up20)))) if len(up20) > 1 and np.std(up20) > 0 else float("nan")
    print(f"within-token: tokens>=10={len(w_ics)} meanIC={ic_mean:.4f} medIC={ic_med:.4f} | "
          f"top20%-tokenMean={np.mean(up20) if up20 else float('nan'):.3f}% "
          f"top10%={np.mean(up10) if up10 else float('nan'):.3f}% top5%={np.mean(up5) if up5 else float('nan'):.3f}% "
          f"(top20 pos-tokens={up20_pos:.2f}, t={up20_t:.2f}) | between-token IC={tok_ic:.4f}")
    print("token pred-quartile (low->high): " + " | ".join(f"Q{i+1}: n={m} meanY={mm:.3f}% win={w:.3f}" for i, (m, mm, w) in enumerate(tq_stats)))
    print("decile | n | meanPnl% | medPnl% | win | sumPnl | tokens")
    dec = []
    for d in range(10):
        lo = int(n * d / 10); hi = int(n * (d + 1) / 10)
        idx = order[lo:hi]; yy = y[idx]
        dec.append({"decile": 10 - d, "n": int(len(idx)), "mean": float(yy.mean()), "win": float((yy > 0).mean()), "sum": float(yy.sum())})
        print(f"  D{10-d:>2} | {len(idx):>6} | {yy.mean():>8.3f} | {np.median(yy):>8.3f} | {(yy>0).mean():.3f} | {yy.sum():>10.1f} | {len(set(tok[idx]))}")
    tops = {}
    for pct in [0.01, 0.05, 0.10, 0.20]:
        k = max(1, int(n * pct))
        yy = y[order[:k]]
        capture = yy.sum() / y.sum() if abs(y.sum()) > 1e-9 else float("nan")
        tops[str(pct)] = {"mean": float(yy.mean()), "win": float((yy > 0).mean()), "sum": float(yy.sum()), "capture": float(capture)}
        print(f"top {pct*100:>4.0f}%: n={k} meanPnl={yy.mean():.3f}% win={(yy>0).mean():.3f} sumPnl={yy.sum():.1f} capture={capture:.2f} tokens={len(set(tok[order[:k]]))}")
    return {"n": int(n), "tokens": int(df.tok.nunique()), "ic_spearman": ic_s, "ic_pearson": ic_p,
            "rmse": rmse, "mae": mae, "base_mean": base_mean, "base_win": base_win,
            "equal_token_mean": float(per_tok.mean()), "within_token_mean_ic": ic_mean,
            "within_token_median_ic": ic_med, "within_token_uplift_top20": float(np.mean(up20)) if up20 else None,
            "within_token_uplift_top10": float(np.mean(up10)) if up10 else None,
            "within_token_uplift_top5": float(np.mean(up5)) if up5 else None,
            "within_token_top20_pos_frac": up20_pos, "within_token_top20_t": up20_t,
            "between_token_ic": tok_ic,
            "token_pred_quartiles": [{"q": i + 1, "n": m, "mean_pnl": mm, "win": w} for i, (m, mm, w) in enumerate(tq_stats)],
            "deciles": dec, "top": tops,
            "pred_mean": float(np.mean(pred)), "pred_std": float(np.std(pred))}


def per_window_test_metrics(y, pred, uid, windows, min_rows=10):
    out = {}
    for w in sorted(set(windows)):
        m = windows == w
        if m.sum() == 0:
            continue
        df = pd.DataFrame({"tok": uid[m], "y": y[m], "pred": pred[m]})
        w_ics, up20, _, _ = within_token_stats(y[m], pred[m], uid[m], min_rows=min_rows)
        gtok = df.groupby("tok").agg(y=("y", "mean"), pred=("pred", "mean"))
        tic = float(gtok["pred"].corr(gtok["y"], method="spearman")) if len(gtok) > 2 and gtok["pred"].nunique() > 1 else float("nan")
        out[w] = {"rows": int(m.sum()), "tokens": int(df.tok.nunique()), "base_mean": float(df.y.mean()),
                  "within_ic": float(np.mean(w_ics)) if w_ics else None, "n_ic_tokens": len(w_ics),
                  "top20_uplift": float(np.mean(up20)) if up20 else None,
                  "top20_t": float(np.mean(up20) / (np.std(up20, ddof=1) / np.sqrt(len(up20)))) if len(up20) > 1 and np.std(up20) > 0 else None,
                  "between_ic": tic}
        wi = out[w]["within_ic"]; tu = out[w]["top20_uplift"]
        print(f"  window {w}: rows={out[w]['rows']} tokens={out[w]['tokens']} baseMean={out[w]['base_mean']:.3f}% "
              f"withinIC={wi if wi is not None else float('nan'):.4f} "
              f"top20={tu if tu is not None else float('nan'):+.3f}% betweenIC={tic:.4f}")
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", action="append", default=[], help="dataset dir (repeatable or comma-separated)")
    ap.add_argument("--signals", action="append", default=None)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--rounds", type=int, default=3000)
    ap.add_argument("--max-depth", type=int, default=6)
    ap.add_argument("--out", default=None)
    ap.add_argument("--clip", type=float, default=0.0, help="winsorize train target at +-clip if >0")
    ap.add_argument("--token-balanced", action="store_true", help="weight train rows by inverse token row count")
    ap.add_argument("--split", choices=["token", "time", "window"], default="token")
    ap.add_argument("--test-window", default="w0")
    ap.add_argument("--valid-window", default="w1")
    ap.add_argument("--min-token-rows", type=int, default=0)
    ap.add_argument("--clf-thresh", type=float, default=0.0)
    ap.add_argument("--clf-metric", choices=["auc", "logloss"], default="logloss")
    ap.add_argument("--min-age-sec", type=float, default=0.0)
    ap.add_argument("--save-preds", default=None)
    ap.add_argument("--top-candidates", default=None, help="write top-N test rows by reg pred to this JSON path")
    ap.add_argument("--top-candidates-n", type=int, default=200)
    ap.add_argument("--skip-clf", action="store_true", help="skip binary classifier (saves time/memory)")
    a = ap.parse_args()
    dirs = []
    for d in a.dir:
        dirs.extend([x for x in d.split(",") if x])
    assert dirs, "missing --dir"
    keys, df_all, metas = read_rows(dirs)
    n_rows = len(df_all)
    priced = df_all["pnl_pct"].notna().to_numpy()
    orig_idx = np.where(priced)[0]
    df = df_all[priced].reset_index(drop=True)
    del df_all
    uid = (df["_window"].astype(str) + "|" + df["token"].astype(str).str.lower())
    toks_lower = df["token"].astype(str).str.lower()
    if a.min_token_rows > 0:
        vc = uid.value_counts()
        keep_uid = set(vc[vc >= a.min_token_rows].index)
        keep_row = uid.isin(keep_uid).to_numpy()
        print(f"min_token_rows={a.min_token_rows}: rows {len(df)} -> {int(keep_row.sum())}, tokens {uid.nunique()} -> {len(keep_uid)}", flush=True)
        df = df[keep_row].reset_index(drop=True)
        orig_idx = orig_idx[keep_row]
        uid = uid[keep_row].reset_index(drop=True)
    print("rows total", n_rows, "priced", len(df), "tokens priced", df["token"].nunique(),
          "windows", sorted(df["_window"].unique().tolist()), flush=True)
    dir_offsets = []
    off = 0
    for meta in metas:
        nr = int(meta["n_rows"])
        dir_offsets.append((off, nr)); off += nr
    dir_masks = []
    for o, nr in dir_offsets:
        sel = orig_idx[(orig_idx >= o) & (orig_idx < o + nr)] - o
        m = np.zeros(nr, dtype=bool); m[sel] = True
        dir_masks.append(m)
    keep_idx, keep, dropped = stream_keep_features(dirs, keys, dir_masks)
    Xc = load_priced_features(dirs, keys, keep_idx, dir_masks)
    print(f"features kept {len(keep)} dropped {len(dropped)} (market/abs/const/missing)", flush=True)
    if a.min_age_sec > 0 and "tokenAgeSec" in keep:
        age_col = Xc[:, keep.index("tokenAgeSec")].astype(np.float64)
        keep_age = np.isfinite(age_col) & (age_col >= a.min_age_sec)
        print(f"min_age_sec={a.min_age_sec}: rows {len(df)} -> {int(keep_age.sum())}", flush=True)
        df = df[keep_age].reset_index(drop=True)
        Xc = np.ascontiguousarray(Xc[keep_age])
        uid = uid[keep_age].reset_index(drop=True)
    if "tokenAgeSec" in keep:
        age_all = Xc[:, keep.index("tokenAgeSec")].astype(np.float32).copy()
    else:
        age_all = np.full(len(df), np.nan, dtype=np.float32)
    windows = df["_window"].astype(str).to_numpy()
    toks_lower = df["token"].astype(str).str.lower()
    if a.split == "token":
        h = {t: int(hashlib.sha1(f"{a.seed}:{t}".encode()).hexdigest()[:8], 16) % 100 for t in uid.unique()}
        grp = uid.map(h).to_numpy()
        tr = grp < 70; va = (grp >= 70) & (grp < 85); te = grp >= 85
    elif a.split == "time":
        first_ts = df.groupby(uid)["fire_ts_ms"].min().sort_values()
        tok_list = list(first_ts.index); n_tok = len(tok_list)
        tr_set = set(tok_list[: int(n_tok * 0.70)])
        va_set = set(tok_list[int(n_tok * 0.70): int(n_tok * 0.85)])
        tr = uid.isin(tr_set).to_numpy(); va = uid.isin(va_set).to_numpy(); te = ~(tr | va)
        print("time split windows: train", sorted(set(windows[tr])), "valid", sorted(set(windows[va])), "test", sorted(set(windows[te])))
    else:
        te = (windows == a.test_window)
        va = (windows == a.valid_window)
        tr = ~(te | va)
        print("window split: train", sorted(set(windows[tr])), "valid", sorted(set(windows[va])), "test", sorted(set(windows[te])))
    print(f"split rows train={tr.sum()} valid={va.sum()} test={te.sum()} | tokens tr={uid[tr].nunique()} va={uid[va].nunique()} te={uid[te].nunique()}")
    for nm, m in [("train", tr), ("valid", va), ("test", te)]:
        print(f"  {nm} window rows: {pd.Series(windows[m]).value_counts().to_dict()}")
    y = df["pnl_pct"].to_numpy(dtype=np.float64)
    tok = uid.to_numpy()
    y_train = y[tr].copy()
    if a.clip > 0:
        y_train = np.clip(y_train, -a.clip, a.clip)
    w_tr = None; w_va = None
    if a.token_balanced:
        cnt = pd.Series(tok[tr]).value_counts()
        w_tr = np.array([1.0 / cnt[t] for t in tok[tr]], dtype=np.float64)
        w_tr *= len(w_tr) / w_tr.sum()
        cntv = pd.Series(tok[va]).value_counts()
        w_va = np.array([1.0 / cntv[t] for t in tok[va]], dtype=np.float64)
        w_va *= len(w_va) / w_va.sum()
    def build_dm(mask, label, weight):
        sub = np.ascontiguousarray(Xc[mask])
        dm = xgb.DMatrix(sub, label=label, weight=weight, feature_names=keep)
        del sub
        return dm
    dtr = build_dm(tr, y_train, w_tr)
    dva = build_dm(va, y[va], w_va)
    dte = build_dm(te, y[te], None)
    del Xc
    params = {
        "objective": "reg:squarederror", "eval_metric": "rmse",
        "eta": 0.05, "max_depth": a.max_depth, "min_child_weight": 30,
        "subsample": 0.8, "colsample_bytree": 0.7, "reg_lambda": 5.0,
        "tree_method": "hist", "nthread": min(8, os.cpu_count() or 4),
    }
    bst = xgb.train(params, dtr, num_boost_round=a.rounds, evals=[(dva, "valid")],
                    early_stopping_rounds=100, verbose_eval=False)
    pred_va = bst.predict(dva, iteration_range=(0, bst.best_iteration + 1))
    pred_te = bst.predict(dte, iteration_range=(0, bst.best_iteration + 1))
    pred_tr = bst.predict(dtr, iteration_range=(0, bst.best_iteration + 1))
    pred_all = np.empty(len(df), dtype=np.float64)
    pred_all[tr] = pred_tr; pred_all[va] = pred_va; pred_all[te] = pred_te
    print("best_iteration", bst.best_iteration)
    res = {"best_iteration": bst.best_iteration, "n_features": len(keep),
           "split": a.split, "token_balanced": bool(a.token_balanced), "clip": a.clip,
           "seed": a.seed, "clf_thresh": a.clf_thresh, "min_token_rows": a.min_token_rows,
           "clf_metric": a.clf_metric, "min_age_sec": a.min_age_sec, "dirs": dirs,
           "kept_features": keep, "dropped_features": dropped}
    res["reg_valid"] = eval_pred("REG valid", y[va], pred_va, tok[va])
    res["reg_test"] = eval_pred("REG test", y[te], pred_te, tok[te])
    print("\n=== REG test per window ===")
    res["reg_test_per_window"] = per_window_test_metrics(y[te], pred_te, tok[te], windows[te])
    print("\n=== Train-quantile threshold applied to test (deployable-style selection) ===")
    thr_rows = []
    for q in [0.5, 0.7, 0.8, 0.9, 0.95]:
        thr = float(np.quantile(pred_tr, q))
        sel = pred_te >= thr
        if sel.sum() == 0:
            continue
        yy = y[te][sel]; tt = tok[te][sel]
        per_t = pd.Series(yy).groupby(tt).mean()
        print(f"  q>{q:.2f} thr={thr:+.3f}: rows={sel.sum()} ({sel.mean()*100:.1f}%) tokens={len(per_t)} "
              f"mean={yy.mean():+.3f}% win={(yy>0).mean():.3f} equal-token-sel-mean={per_t.mean():+.3f}%")
        thr_rows.append({"q": q, "thr": thr, "rows": int(sel.sum()), "tokens": int(len(per_t)),
                         "mean": float(yy.mean()), "win": float((yy > 0).mean()),
                         "equal_token_sel_mean": float(per_t.mean())})
    res["test_threshold_selection"] = thr_rows
    imp = bst.get_score(importance_type="gain")
    top = sorted(imp.items(), key=lambda kv: -kv[1])[:40]
    print("\nTop 40 gain importance:")
    for k, v in top:
        print(f"  {k:<42} {v:.1f}")
    res["top_gain"] = [{"key": k, "gain": float(v)} for k, v in top]
    if not a.skip_clf:
        # binary classifier
        ybin = (y > a.clf_thresh).astype(np.float32)
        dbtr = dtr; dbva = dva; dbte = dte
        dbtr.set_label(ybin[tr]); dbva.set_label(ybin[va]); dbte.set_label(ybin[te])
        params_c = dict(params); params_c.update({"objective": "binary:logistic", "eval_metric": a.clf_metric})
        bstc = xgb.train(params_c, dbtr, num_boost_round=a.rounds, evals=[(dbva, "valid")],
                         early_stopping_rounds=100, verbose_eval=False)
        pc = bstc.predict(dbte, iteration_range=(0, bstc.best_iteration + 1))
        pc_va = bstc.predict(dbva, iteration_range=(0, bstc.best_iteration + 1))
        pc_tr = bstc.predict(dbtr, iteration_range=(0, bstc.best_iteration + 1))
        prob_all = np.empty(len(df), dtype=np.float64)
        prob_all[tr] = pc_tr; prob_all[va] = pc_va; prob_all[te] = pc
        yt = ybin[te]
        print(f"\n=== CLF test (n={len(yt)}) best_iter={bstc.best_iteration} ===")
        auc_v = auc_t = ap_v = ap_t = None
        try:
            from sklearn.metrics import roc_auc_score, average_precision_score
            auc_v = float(roc_auc_score(ybin[va], pc_va)); ap_v = float(average_precision_score(ybin[va], pc_va))
            auc_t = float(roc_auc_score(yt, pc)); ap_t = float(average_precision_score(yt, pc))
            print("valid AUC", round(auc_v, 4), "AP", round(ap_v, 4), "| test AUC", round(auc_t, 4), "AP", round(ap_t, 4))
        except Exception as e:
            print("sklearn missing", e)
        res["clf"] = {"best_iteration": bstc.best_iteration, "valid_auc": auc_v, "valid_ap": ap_v,
                      "test_auc": auc_t, "test_ap": ap_t,
                      "eval_valid": eval_pred("CLF valid (prob as score)", y[va], pc_va, tok[va]),
                      "eval_test": eval_pred("CLF test (prob as score)", y[te], pc, tok[te]),
                      "top_gain": [{"key": k, "gain": float(v)} for k, v in sorted(bstc.get_score(importance_type="gain").items(), key=lambda kv: -kv[1])[:40]]}
    else:
        bstc = None; pc = pc_va = pc_tr = prob_all = None
        res["clf"] = None
    if a.save_preds:
        toks_lower_np = toks_lower.to_numpy()
        save_kwargs = dict(
            pred_te=pred_te, y_te=y[te], tok_te=tok[te], win_te=windows[te],
            fire_te=df["fire_ts_ms"].to_numpy(dtype=np.float64)[te],
            age_te=age_all[te], pred_all=pred_all, y_all=y, tok_all=tok,
            win_all=windows, age_all=age_all,
            fire_all=df["fire_ts_ms"].to_numpy(dtype=np.float64),
            token_te=toks_lower_np[te],
            hold_te=df["hold_sec"].to_numpy(dtype=np.float64)[te],
            exit_reason_te=df["exit_reason"].astype(str).to_numpy()[te],
            platform_te=df["platform"].astype(str).to_numpy()[te],
            token_type_te=np.array([str(x) for x in df["token_type"].to_numpy()[te]]),
            entry_price_te=df["entry_price_usd"].to_numpy(dtype=np.float64)[te],
        )
        if prob_all is not None:
            save_kwargs["clf_prob_te"] = pc
            save_kwargs["clf_prob_all"] = prob_all
        np.savez_compressed(a.save_preds, **save_kwargs)
    if a.top_candidates:
        dte_df = df[te].reset_index(drop=True)
        predw = pd.Series(pred_te).groupby(tok[te]).rank(pct=True).to_numpy()
        cand = pd.DataFrame({
            "window": windows[te],
            "token": toks_lower[te],
            "fire_ts_ms": dte_df["fire_ts_ms"].to_numpy(),
            "pnl_pct": y[te],
            "hold_sec": dte_df["hold_sec"].to_numpy(),
            "exit_reason": dte_df["exit_reason"].to_numpy(),
            "reg_pred": pred_te,
            "within_pctile": predw,
            "age": age_all[te],
            "platform": dte_df["platform"].to_numpy(),
            "token_type": dte_df["token_type"].to_numpy(),
        })
        if pc is not None:
            cand["clf_prob"] = pc
        cand = cand.sort_values("reg_pred", ascending=False).head(a.top_candidates_n)
        cand.to_json(a.top_candidates, orient="records", indent=1, force_ascii=False)
        print(f"top candidates written: {a.top_candidates} ({len(cand)})")
    if a.signals:
        print("signals scoring skipped (memory-optimized mode frees feature matrix)", flush=True)
    if a.out:
        json.dump(res, open(a.out, "w"), indent=1, default=lambda o: float(o) if hasattr(o, "item") else str(o))


if __name__ == "__main__":
    main()
