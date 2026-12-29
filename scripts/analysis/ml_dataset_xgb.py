#!/usr/bin/env python3
"""Pilot XGBoost evaluation on `richer-cli ml-dataset` output.

Reads meta.json + rows.jsonl.gz + features.f32.gz, builds a token-grouped
train/valid/test split, trains XGBoost regressor (pnl_pct) and classifier
(pnl>0), and prints IC / decile lift / top-return metrics + feature importance.

Usage: python3 scripts/analysis/ml_dataset_xgb.py --dir <datasetDir> [--signals <signals.json>] [--out res.json]
"""
import argparse, gzip, hashlib, json, math, os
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

def load_dataset(d):
    meta = json.load(open(os.path.join(d, "meta.json")))
    keys = meta["feature_keys"]
    nk = len(keys); nr = meta["n_rows"]
    feat = np.frombuffer(gzip.open(os.path.join(d, "features.f32.gz"), "rb").read(), dtype=np.float32)
    assert feat.size == nr * nk, (feat.size, nr * nk)
    feat = feat.reshape(nr, nk)
    rows = []
    with gzip.open(os.path.join(d, "rows.jsonl.gz"), "rt") as f:
        for line in f:
            if line.strip():
                rows.append(json.loads(line))
    assert len(rows) == nr
    return meta, pd.DataFrame(rows), pd.DataFrame(feat, columns=keys)

def feature_clean(X, keys):
    keep = []; dropped = {}
    for i, k in enumerate(keys):
        if k.startswith("market") and k != "marketCap":
            dropped[k] = "market_cross_section"; continue
        if k in ABS_EXCLUDE:
            dropped[k] = "abs_price_time"; continue
        col = X.iloc[:, i].to_numpy(dtype=np.float64)
        fin = np.isfinite(col)
        if fin.sum() < len(col) * 0.005:
            dropped[k] = "missing>99.5%"; continue
        if fin.sum() > 0 and np.all(col[fin] == col[fin][0]):
            dropped[k] = "constant"; continue
        keep.append(k)
    return X[keep].astype(np.float32), keep, dropped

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
    # within-token selection metrics (timing ability conditional on token)
    w_ics = []; up20 = []; up10 = []; up5 = []
    for t, g in df.groupby("tok"):
        if len(g) < 10:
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
    print("token pred-quartile (low->high): " + " | ".join(f"Q{i+1}: n={n} meanY={m:.3f}% win={w:.3f}" for i,(n,m,w) in enumerate(tq_stats)))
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
            "token_pred_quartiles": [{"q": i + 1, "n": n, "mean_pnl": m, "win": w} for i, (n, m, w) in enumerate(tq_stats)],
            "deciles": dec, "top": tops,
            "pred_mean": float(np.mean(pred)), "pred_std": float(np.std(pred))}

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", required=True)
    ap.add_argument("--signals", default=None)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--rounds", type=int, default=3000)
    ap.add_argument("--max-depth", type=int, default=6)
    ap.add_argument("--out", default=None)
    ap.add_argument("--clip", type=float, default=0.0, help="winsorize train target at +-clip if >0")
    ap.add_argument("--token-balanced", action="store_true", help="weight train rows by inverse token row count")
    ap.add_argument("--split", choices=["token", "time"], default="token")
    ap.add_argument("--min-token-rows", type=int, default=0)
    ap.add_argument("--clf-thresh", type=float, default=0.0)
    ap.add_argument("--clf-metric", choices=["auc", "logloss"], default="logloss")
    ap.add_argument("--min-age-sec", type=float, default=0.0)
    ap.add_argument("--save-preds", default=None)
    a = ap.parse_args()
    meta, df_all, X_all = load_dataset(a.dir)
    mask = df_all["pnl_pct"].notna().to_numpy()
    df = df_all[mask].reset_index(drop=True)
    X = X_all[mask].reset_index(drop=True)
    if a.min_token_rows > 0:
        cnt_all = df["token"].astype(str).str.lower().value_counts()
        keep_tok = set(cnt_all[cnt_all >= a.min_token_rows].index)
        keep_row = df["token"].astype(str).str.lower().isin(keep_tok).to_numpy()
        print(f"min_token_rows={a.min_token_rows}: rows {len(df)} -> {int(keep_row.sum())}, tokens {df.token.nunique()} -> {len(keep_tok)}")
        df = df[keep_row].reset_index(drop=True)
        X = X[keep_row].reset_index(drop=True)
        mask = np.isin(np.arange(len(mask)), np.where(mask)[0][keep_row])
    if a.min_age_sec > 0:
        age_col = X["tokenAgeSec"].to_numpy(dtype=np.float64)
        keep_age = np.isfinite(age_col) & (age_col >= a.min_age_sec)
        print(f"min_age_sec={a.min_age_sec}: rows {len(df)} -> {int(keep_age.sum())}, tokens {df.token.nunique()} -> {df.token.astype(str).str.lower()[keep_age].nunique()}")
        df = df[keep_age].reset_index(drop=True)
        X = X[keep_age].reset_index(drop=True)
    print("rows total", len(df_all), "priced", len(df), "tokens priced", df["token"].nunique())
    print("exits", meta.get("exits_by_reason"))
    Xc, keep, dropped = feature_clean(X, list(X.columns))
    print(f"features kept {len(keep)} dropped {len(dropped)} (market/abs/const/missing)")
    toks = df["token"].astype(str).str.lower()
    if a.split == "token":
        h = {t: int(hashlib.sha1(f"{a.seed}:{t}".encode()).hexdigest()[:8], 16) % 100 for t in toks.unique()}
        grp = toks.map(h).to_numpy()
        tr = grp < 70; va = (grp >= 70) & (grp < 85); te = grp >= 85
    else:
        first_ts = df.groupby(toks)["fire_ts_ms"].min().sort_values()
        tok_list = list(first_ts.index)
        n_tok = len(tok_list)
        tr_set = set(tok_list[: int(n_tok * 0.70)])
        va_set = set(tok_list[int(n_tok * 0.70): int(n_tok * 0.85)])
        tr = toks.isin(tr_set).to_numpy(); va = toks.isin(va_set).to_numpy(); te = ~(tr | va)
    print(f"split rows train={tr.sum()} valid={va.sum()} test={te.sum()} | tokens tr={len(set(toks[tr]))} va={len(set(toks[va]))} te={len(set(toks[te]))}")
    y = df["pnl_pct"].to_numpy(dtype=np.float64)
    hold = df["hold_sec"].to_numpy(dtype=np.float64)
    tok = toks.to_numpy()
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
    dtr = xgb.DMatrix(Xc[tr], label=y_train, weight=w_tr, feature_names=keep)
    dva = xgb.DMatrix(Xc[va], label=y[va], weight=w_va, feature_names=keep)
    dte = xgb.DMatrix(Xc[te], label=y[te], feature_names=keep)
    params = {
        "objective": "reg:squarederror", "eval_metric": "rmse",
        "eta": 0.05, "max_depth": a.max_depth, "min_child_weight": 30,
        "subsample": 0.8, "colsample_bytree": 0.7, "reg_lambda": 5.0,
        "tree_method": "hist", "nthread": 8,
    }
    bst = xgb.train(params, dtr, num_boost_round=a.rounds, evals=[(dva, "valid")],
                    early_stopping_rounds=100, verbose_eval=False)
    pred_va = bst.predict(dva, iteration_range=(0, bst.best_iteration + 1))
    pred_te = bst.predict(dte, iteration_range=(0, bst.best_iteration + 1))
    print("best_iteration", bst.best_iteration)
    res = {"best_iteration": bst.best_iteration, "n_features": len(keep),
           "split": a.split, "token_balanced": bool(a.token_balanced), "clip": a.clip,
           "seed": a.seed, "clf_thresh": a.clf_thresh, "min_token_rows": a.min_token_rows,
           "clf_metric": a.clf_metric, "min_age_sec": a.min_age_sec,
           "kept_features": keep, "dropped_features": dropped}
    if a.save_preds:
        age_save = X["tokenAgeSec"].to_numpy(dtype=np.float32) if "tokenAgeSec" in X.columns else np.full(len(df), np.nan, dtype=np.float32)
        np.savez_compressed(a.save_preds, pred_te=pred_te, y_te=y[te], tok_te=tok[te],
                            fire_te=df["fire_ts_ms"].to_numpy(dtype=np.float64)[te],
                            age_te=age_save[te], pred_all=bst.predict(xgb.DMatrix(Xc, feature_names=keep), iteration_range=(0, bst.best_iteration + 1)),
                            y_all=y, tok_all=tok, age_all=age_save, fire_all=df["fire_ts_ms"].to_numpy(dtype=np.float64))
    res["reg_valid"] = eval_pred("REG valid", y[va], pred_va, tok[va])
    res["reg_test"] = eval_pred("REG test", y[te], pred_te, tok[te])
    pred_tr = bst.predict(dtr, iteration_range=(0, bst.best_iteration + 1))
    thr_rows = []
    print("\n=== Train-quantile threshold applied to test (deployable-style selection) ===")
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
    # binary classifier
    ybin = (y > a.clf_thresh).astype(np.float32)
    dbtr = xgb.DMatrix(Xc[tr], label=ybin[tr], weight=w_tr, feature_names=keep)
    dbva = xgb.DMatrix(Xc[va], label=ybin[va], weight=w_va, feature_names=keep)
    dbte = xgb.DMatrix(Xc[te], label=ybin[te], feature_names=keep)
    params_c = dict(params); params_c.update({"objective": "binary:logistic", "eval_metric": a.clf_metric})
    bstc = xgb.train(params_c, dbtr, num_boost_round=a.rounds, evals=[(dbva, "valid")],
                     early_stopping_rounds=100, verbose_eval=False)
    pc = bstc.predict(dbte, iteration_range=(0, bstc.best_iteration + 1))
    pc_va = bstc.predict(dbva, iteration_range=(0, bstc.best_iteration + 1))
    yt = ybin[te]
    order = np.argsort(-pc)
    print(f"\n=== CLF test (n={len(yt)}) best_iter={bstc.best_iteration} ===")
    try:
        from sklearn.metrics import roc_auc_score, average_precision_score
        auc_v = float(roc_auc_score(ybin[va], pc_va)); ap_v = float(average_precision_score(ybin[va], pc_va))
        auc_t = float(roc_auc_score(yt, pc)); ap_t = float(average_precision_score(yt, pc))
        print("valid AUC", round(auc_v, 4), "AP", round(ap_v, 4), "| test AUC", round(auc_t, 4), "AP", round(ap_t, 4))
    except Exception as e:
        print("sklearn missing", e); auc_v = auc_t = ap_v = ap_t = None
    res["clf"] = {"best_iteration": bstc.best_iteration, "valid_auc": auc_v, "valid_ap": ap_v,
                  "test_auc": auc_t, "test_ap": ap_t,
                  "eval_valid": eval_pred("CLF valid (prob as score)", y[va], pc_va, tok[va]),
                  "eval_test": eval_pred("CLF test (prob as score)", y[te], pc, tok[te]),
                  "top_gain": [{"key": k, "gain": float(v)} for k, v in sorted(bstc.get_score(importance_type="gain").items(), key=lambda kv: -kv[1])[:40]]}
    yt = ybin[te]
    # optional: model predictions on actual strategy buy-signal frames in this slice
    if a.signals:
        sigs = json.load(open(a.signals))
        idx_map = {}
        for i, (t, fts) in enumerate(zip(df["token"].astype(str).str.lower(), df["fire_ts_ms"])):
            idx_map[(t, int(round(fts)))] = i
        matched = 0; sig_rows = []
        for s in sigs:
            if s.get("action") != "buy" or s.get("ts_ms") is None:
                continue
            key = (s["token"].lower(), int(round(s["ts_ms"])))
            fi = idx_map.get(key)
            if fi is None:
                for d in range(-2, 3):
                    fi = idx_map.get((key[0], key[1] + d))
                    if fi is not None: break
            if fi is None:
                continue
            matched += 1
            sig_rows.append(fi)
        if sig_rows:
            Xs = Xc.iloc[sig_rows]
            ps = bst.predict(xgb.DMatrix(Xs, feature_names=keep), iteration_range=(0, bst.best_iteration + 1))
            sig_meta = df.iloc[sig_rows][["token", "fire_ts_ms", "pnl_pct", "exit_reason", "hold_sec"]].copy()
            sig_meta["reg_pred"] = ps
            psc = bstc.predict(xgb.DMatrix(Xs, feature_names=keep), iteration_range=(0, bstc.best_iteration + 1))
            sig_meta["clf_prob"] = psc
            all_pred = bst.predict(xgb.DMatrix(Xc, feature_names=keep), iteration_range=(0, bst.best_iteration + 1))
            all_prob = bstc.predict(xgb.DMatrix(Xc, feature_names=keep), iteration_range=(0, bstc.best_iteration + 1))
            sig_meta["reg_pctile_all"] = [(all_pred <= p).mean() for p in ps]
            sig_meta["clf_pctile_all"] = [(all_prob <= p).mean() for p in psc]
            reg_within = []; clf_within = []
            for i_s, fi_s in enumerate(sig_rows):
                same = tok == tok[fi_s]
                reg_within.append(float((all_pred[same] <= ps[i_s]).mean()))
                clf_within.append(float((all_prob[same] <= psc[i_s]).mean()))
            sig_meta["reg_pctile_within"] = reg_within
            sig_meta["clf_pctile_within"] = clf_within
            print(f"\n=== Actual strategy buy-signal rows matched: {matched} ===")
            print(sig_meta.to_string(index=False))
            print(f"signals mean pnl={sig_meta.pnl_pct.mean():.3f}% win={(sig_meta.pnl_pct>0).mean():.3f} "
                  f"| all rows mean={y.mean():.3f}% win={(y>0).mean():.3f} "
                  f"| signal clf_prob mean={sig_meta.clf_prob.mean():.3f} (all {all_prob.mean():.3f}) "
                  f"| signal clf_pctile mean={sig_meta.clf_pctile_all.mean():.3f}")
            res["signal_rows"] = sig_meta.to_dict(orient="records")
            res["signal_summary"] = {"matched": int(matched), "mean_pnl": float(sig_meta.pnl_pct.mean()),
                                     "win": float((sig_meta.pnl_pct > 0).mean()),
                                     "clf_prob_mean": float(sig_meta.clf_prob.mean()),
                                     "clf_pctile_mean": float(sig_meta.clf_pctile_all.mean()),
                                     "reg_pctile_within_mean": float(sig_meta.reg_pctile_within.mean())}
    if a.out:
        json.dump(res, open(a.out, "w"), indent=1, default=lambda o: float(o) if hasattr(o, "item") else str(o))

if __name__ == "__main__":
    main()
