#!/usr/bin/env python3
"""新划分（T565）上的 XGBoost 阈值/超参细扫 + 模型 JSON 导出（供 Rust 引擎推理）。"""
import argparse, json, os, re, sys
import numpy as np
import pandas as pd
import xgboost as xgb

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ml_early_model as mm

CONFIGS = [
    # name, clip_lo, clip_hi, depth, mcw, eta, sub, col, lam
    ("c50_base",      -50,  50, 6, 30, 0.05, 0.8, 0.7, 5.0),
    ("c200_base",     -50, 200, 6, 30, 0.05, 0.8, 0.7, 5.0),
    ("c50_d7_mcw10",  -50,  50, 7, 10, 0.05, 0.8, 0.7, 5.0),
    ("c200_d7_mcw10", -50, 200, 7, 10, 0.05, 0.8, 0.7, 5.0),
    ("c50_d5_eta03",  -50,  50, 5, 30, 0.03, 0.8, 0.7, 5.0),
    ("c200_d5_eta03", -50, 200, 5, 30, 0.03, 0.8, 0.7, 5.0),
]


def add_row_extras(Xtr, dtr, Xte, dte, keys):
    def build(df):
        ta = pd.to_numeric(df["tradable_age_sec"], errors="coerce").to_numpy(dtype=np.float32)
        cols = [ta, np.isfinite(ta).astype(np.float32)]
        names = ["row_tradable_age_sec", "row_has_tradable_age"]
        tts = df["token_type"].astype(str).fillna("null").to_numpy()
        return cols, names, tts
    tr_cols, ex_names, tr_tt = build(dtr)
    te_cols, _, te_tt = build(dte)
    cats = sorted(set(tr_tt.tolist()))
    for c in cats:
        tr_cols.append((tr_tt == c).astype(np.float32))
        te_cols.append((te_tt == c).astype(np.float32))
        ex_names.append(f"row_token_type={c}")
    Xtr = np.concatenate([Xtr] + [c.reshape(-1, 1).astype(np.float32) for c in tr_cols], axis=1)
    Xte = np.concatenate([Xte] + [c.reshape(-1, 1).astype(np.float32) for c in te_cols], axis=1)
    keys = list(keys) + ex_names
    return Xtr, Xte, keys


def export_model(bst, names, path):
    cfg = json.loads(bst.save_config())
    raw_bs = cfg["learner"]["learner_model_param"]["base_score"]
    m = re.search(r"[-+]?\d*\.?\d+(?:[eE][-+]?\d+)?", str(raw_bs))
    base_score = float(m.group(0)) if m else 0.5
    fidx = {n: i for i, n in enumerate(names)}
    trees = []
    for dump in bst.get_dump(dump_format="json"):
        root = json.loads(dump)
        id2idx = {}
        nodes = []

        def collect(n):
            nid = int(n["nodeid"])
            id2idx[nid] = len(nodes)
            nodes.append(None)
            if "leaf" in n:
                nodes[id2idx[nid]] = {"f": -1, "t": 0.0, "l": 0, "r": 0, "m": 0, "v": float(n["leaf"])}
            else:
                for c in n.get("children", []):
                    collect(c)

        collect(root)

        def fill(n):
            nid = int(n["nodeid"])
            idx = id2idx[nid]
            if "leaf" in n:
                nodes[idx] = {"f": -1, "t": 0.0, "l": 0, "r": 0, "m": 0, "v": float(n["leaf"])}
            else:
                feat = n["split"]
                if feat not in fidx:
                    raise KeyError(f"export: unknown split feature {feat}")
                nodes[idx] = {
                    "f": fidx[feat],
                    "t": float(n["split_condition"]),
                    "l": id2idx[int(n["yes"])],
                    "r": id2idx[int(n["no"])],
                    "m": id2idx[int(n["missing"])],
                    "v": 0.0,
                }
                for c in n.get("children", []):
                    fill(c)

        fill(root)
        trees.append({"nodes": nodes})
    obj = {"base_score": base_score, "features": names, "trees": trees}
    with open(path, "w") as f:
        json.dump(obj, f)
    return base_score, len(trees)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--train-dir", action="append", required=True)
    ap.add_argument("--test-dir", action="append", required=True)
    ap.add_argument("--feature-json", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--folds", type=int, default=4)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--rounds", type=int, default=2000)
    ap.add_argument("--nthread", type=int, default=4)
    args = ap.parse_args()
    train_dirs = [d for x in args.train_dir for d in x.split(",") if d]
    test_dirs = [d for x in args.test_dir for d in x.split(",") if d]
    os.makedirs(args.out_dir, exist_ok=True)
    keys0 = json.load(open(os.path.join(train_dirs[0], "meta.json")))["feature_keys"]
    Xtr_raw, dtr, keys = mm.load_early(train_dirs, ref_keys=keys0, token_age_max=60,
                                       ta_filter=False, label="train")
    Xte_raw, dte, _ = mm.load_early(test_dirs, ref_keys=keys, token_age_max=60,
                                    ta_filter=False, label="test")
    Xtr_raw, Xte_raw, keys = add_row_extras(Xtr_raw, dtr, Xte_raw, dte, keys)
    feat_spec = json.load(open(args.feature_json))
    names = feat_spec["features"] if isinstance(feat_spec, dict) and "features" in feat_spec else feat_spec
    missing = [k for k in names if k not in keys]
    if missing:
        raise SystemExit(f"missing features: {missing}")
    idx = [keys.index(k) for k in names]
    X = np.ascontiguousarray(Xtr_raw[:, idx], dtype=np.float32)
    Xte = np.ascontiguousarray(Xte_raw[:, idx], dtype=np.float32)
    y = dtr.pnl_pct.to_numpy(dtype=np.float64)
    uid = dtr.uid.to_numpy()
    fids = mm.fold_ids_for(uid, args.folds, args.seed)
    print(f"train rows={len(dtr)} tokens={dtr.uid.nunique()} | test rows={len(dte)} tokens={dte.uid.nunique()} | features={len(names)}", flush=True)
    qs = [round(0.80 + 0.01 * i, 2) for i in range(0, 19)]  # 0.80..0.98
    out = {"features": names, "folds": args.folds, "qs": qs, "configs": {}}
    for (cname, clo, chi, depth, mcw, eta, sub, col, lam) in CONFIGS:
        print(f"\n=== {cname} clip=[{clo},{chi}] d={depth} mcw={mcw} eta={eta} ===", flush=True)
        params = {
            "objective": "reg:squarederror", "eval_metric": "rmse", "eta": eta,
            "max_depth": depth, "min_child_weight": mcw, "subsample": sub,
            "colsample_bytree": col, "reg_lambda": lam, "tree_method": "hist",
            "nthread": args.nthread,
        }
        lab = np.clip(y, clo, chi)
        oof = np.full(len(y), np.nan)
        bis = []
        for f in range(args.folds):
            tr = fids != f; va = fids == f
            dmtr = xgb.DMatrix(np.ascontiguousarray(X[tr]), label=lab[tr], feature_names=names)
            dmva = xgb.DMatrix(np.ascontiguousarray(X[va]), label=lab[va], feature_names=names)
            bst = xgb.train(params, dmtr, num_boost_round=args.rounds, evals=[(dmva, "valid")],
                            early_stopping_rounds=100, verbose_eval=False)
            bi = int(bst.best_iteration)
            bis.append(bi)
            oof[va] = bst.predict(dmva, iteration_range=(0, bi + 1))
            del dmtr, dmva
        nrounds = int(np.median(bis)) + 1
        print("  best_iters", bis, "full_rounds", nrounds, flush=True)
        dmtr = xgb.DMatrix(np.ascontiguousarray(X), label=lab, feature_names=names)
        bst = xgb.train(params, dmtr, num_boost_round=nrounds, verbose_eval=False)
        dmte = xgb.DMatrix(np.ascontiguousarray(Xte), feature_names=names)
        pred_te = bst.predict(dmte)
        model_path = os.path.join(args.out_dir, f"{cname}.json")
        base_score, ntrees = export_model(bst, names, model_path)
        print(f"  exported {model_path} base_score={base_score} trees={ntrees}", flush=True)
        thrs = []
        for q in qs:
            thr = float(np.quantile(oof, q))
            so = mm.first_stats(dtr, oof >= thr)
            st = mm.first_stats(dte, pred_te >= thr)
            thrs.append({"q": q, "thr": thr, "oof": so, "test": st})
            if q in (0.90, 0.93, 0.95, 0.97):
                print(f"  q>{q:.2f} thr={thr:+.3f} | OOF {mm.fmt_stats(so)}", flush=True)
                print(f"                 TEST {mm.fmt_stats(st)}", flush=True)
        out["configs"][cname] = {
            "clip": [clo, chi], "depth": depth, "mcw": mcw, "eta": eta, "sub": sub,
            "col": col, "lam": lam, "best_iters": bis, "full_rounds": nrounds,
            "base_score": base_score, "n_trees": ntrees, "model_path": model_path,
            "thresholds": thrs,
        }
        del dmtr, dmte, bst
    json.dump(out, open(args.out, "w"), indent=1, ensure_ascii=False,
              default=lambda o: float(o) if hasattr(o, "item") else str(o))
    print("written", args.out, flush=True)


if __name__ == "__main__":
    main()
