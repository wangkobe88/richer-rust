#!/usr/bin/env python3
"""早期模型目标/权重/标签变体对比（只读离线；复用 ml_early_model 加载与指标）。"""
import argparse, json, os, sys
import numpy as np
import pandas as pd
import xgboost as xgb

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ml_early_model as mm

VARIANTS = {
    # name: (objective, weight_mode, clip_low, clip_high, bin_threshold)
    "reg_tok_c50":      ("reg", "token", -50.0, 50.0, None),
    "reg_row_c50":      ("reg", "row",   -50.0, 50.0, None),
    "reg_tok_c200":     ("reg", "token", -50.0, 200.0, None),
    "reg_row_c200":     ("reg", "row",   -50.0, 200.0, None),
    "reg_tok_neg10":    ("reg", "token", -10.0, 200.0, None),
    "reg_row_neg10":    ("reg", "row",   -10.0, 200.0, None),
    "bin_tok_gt0":      ("bin", "token", None, None, 0.0),
    "bin_row_gt0":      ("bin", "row",   None, None, 0.0),
    "bin_tok_gt10":     ("bin", "token", None, None, 10.0),
    "bin_row_gt10":     ("bin", "row",   None, None, 10.0),
    "bin_tok_gt25":     ("bin", "token", None, None, 25.0),
}


def weights(uids, mode):
    if mode == "row":
        return np.ones(len(uids), dtype=np.float64)
    return mm.balance_weights(uids)


def run_variant(X, y, uid, fids, Xte, dte, names, spec, args):
    obj, wmode, clo, chi, bthr = spec
    folds = args.folds
    oof = np.full(len(y), np.nan)
    bis = []
    params = {
        "eta": 0.05, "max_depth": args.max_depth, "min_child_weight": 30,
        "subsample": 0.8, "colsample_bytree": 0.7, "reg_lambda": 5.0,
        "tree_method": "hist", "nthread": args.nthread,
    }
    if obj == "reg":
        params.update({"objective": "reg:squarederror", "eval_metric": "rmse"})
        lab = np.clip(y, clo, chi)
        ev_label = np.clip(y, clo, chi)
    else:
        params.update({"objective": "binary:logistic", "eval_metric": "auc"})
        lab = (y > bthr).astype(np.float32)
        ev_label = lab
    for f in range(folds):
        tr = fids != f; va = fids == f
        wtr = weights(uid[tr], wmode)
        wva = weights(uid[va], wmode)
        dtr = xgb.DMatrix(np.ascontiguousarray(X[tr]), label=lab[tr], weight=wtr, feature_names=names)
        dva = xgb.DMatrix(np.ascontiguousarray(X[va]), label=ev_label[va], weight=wva, feature_names=names)
        bst = xgb.train(params, dtr, num_boost_round=args.rounds, evals=[(dva, "valid")],
                        early_stopping_rounds=100, verbose_eval=False)
        bi = int(bst.best_iteration)
        bis.append(bi)
        oof[va] = bst.predict(dva, iteration_range=(0, bi + 1))
        del dtr, dva
    nrounds = int(np.median(bis)) + 1
    dtr = xgb.DMatrix(np.ascontiguousarray(X), label=lab, weight=weights(uid, wmode), feature_names=names)
    bst = xgb.train(params, dtr, num_boost_round=nrounds, verbose_eval=False)
    dte_x = xgb.DMatrix(np.ascontiguousarray(Xte), feature_names=names)
    pred_te = bst.predict(dte_x)
    return oof, pred_te, bis, nrounds


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--train-dir", action="append", required=True)
    ap.add_argument("--test-dir", action="append", required=True)
    ap.add_argument("--ta-mode", choices=["old", "none"], default="old")
    ap.add_argument("--top-from", default=None, help="json file from ml_early_model; use models[80].features")
    ap.add_argument("--top-key", default="80")
    ap.add_argument("--top-k", type=int, default=80)
    ap.add_argument("--variants", default="reg_tok_c50,reg_row_c50,reg_tok_c200,reg_row_c200,reg_tok_neg10,bin_tok_gt0,bin_tok_gt10")
    ap.add_argument("--folds", type=int, default=4)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--rounds", type=int, default=2000)
    ap.add_argument("--max-depth", type=int, default=6)
    ap.add_argument("--nthread", type=int, default=4)
    ap.add_argument("--qs", default="0.8,0.85,0.9,0.95")
    ap.add_argument("--row-extras", action="store_true",
                    help="追加行级可用字段：tradable_age_sec + has 标记 + token_type one-hot")
    ap.add_argument("--select-top-k", type=int, default=0,
                    help="不用 --top-from 时：先在当前训练集上用 85/15 token 分组模型按 gain 选 top-K")
    ap.add_argument("--out", default=None)
    a = ap.parse_args()
    train_dirs = [d for x in a.train_dir for d in x.split(",") if d]
    test_dirs = [d for x in a.test_dir for d in x.split(",") if d]
    ta_filter = a.ta_mode == "old"
    Xtr_raw, dtr, keys = mm.load_early(train_dirs, ta_min=0, ta_max=12, token_age_max=60,
                                       label="train", ta_filter=ta_filter)
    Xte_raw, dte, _ = mm.load_early(test_dirs, ref_keys=keys, ta_min=0, ta_max=12, token_age_max=60,
                                    label="test", ta_filter=ta_filter)
    y = dtr.pnl_pct.to_numpy(dtype=np.float64)
    uid = dtr.uid.to_numpy()
    print(f"train rows={len(dtr)} tokens={dtr.uid.nunique()} | test rows={len(dte)} tokens={dte.uid.nunique()} ta_mode={a.ta_mode}", flush=True)
    if a.row_extras:
        def build_extras(df):
            ta = pd.to_numeric(df["tradable_age_sec"], errors="coerce").to_numpy(dtype=np.float32)
            cols = [ta, np.isfinite(ta).astype(np.float32)]
            names = ["row_tradable_age_sec", "row_has_tradable_age"]
            tts = df["token_type"].astype(str).fillna("null").to_numpy()
            return cols, names, tts
        tr_cols, ex_names, tr_tt = build_extras(dtr)
        te_cols, _, te_tt = build_extras(dte)
        import pandas as _pd
        cats = sorted(set(tr_tt.tolist()))
        for c in cats:
            tr_cols.append((tr_tt == c).astype(np.float32))
            te_cols.append((te_tt == c).astype(np.float32))
            ex_names.append(f"row_token_type={c}")
        Xtr_raw = np.concatenate([Xtr_raw] + [c.reshape(-1, 1).astype(np.float32) for c in tr_cols], axis=1)
        Xte_raw = np.concatenate([Xte_raw] + [c.reshape(-1, 1).astype(np.float32) for c in te_cols], axis=1)
        keys = list(keys) + ex_names
        print("row extras added:", ex_names, flush=True)
    Xtr, keep, dropped = mm.clean_features(Xtr_raw, keys)
    keep_idx = [keys.index(k) for k in keep]
    fids = mm.fold_ids_for(uid, a.folds, a.seed)
    if a.top_from:
        res0 = json.load(open(a.top_from))
        fnames = list(res0["models"][a.top_key]["features"])
        if a.row_extras:
            fnames += [k for k in keep if k.startswith("row_")]
        idx = [keep.index(x) for x in fnames]
        names = [keep[i] for i in idx]
        X = np.ascontiguousarray(Xtr[:, idx])
        Xtest = np.ascontiguousarray(Xte_raw[:, [keep_idx[i] for i in idx]])
    elif a.select_top_k > 0:
        tr = fids != 0; va = fids == 0
        sel_params = {
            "objective": "reg:squarederror", "eval_metric": "rmse", "eta": 0.05,
            "max_depth": a.max_depth, "min_child_weight": 30, "subsample": 0.8,
            "colsample_bytree": 0.7, "reg_lambda": 5.0, "tree_method": "hist", "nthread": a.nthread,
        }
        sel_dtr = xgb.DMatrix(np.ascontiguousarray(Xtr[tr]), label=np.clip(y[tr], -50.0, 50.0),
                              weight=weights(uid[tr], "row"), feature_names=keep)
        sel_dva = xgb.DMatrix(np.ascontiguousarray(Xtr[va]), label=np.clip(y[va], -50.0, 50.0),
                              weight=weights(uid[va], "row"), feature_names=keep)
        bst = xgb.train(sel_params, sel_dtr, num_boost_round=a.rounds, evals=[(sel_dva, "valid")],
                        early_stopping_rounds=100, verbose_eval=False)
        imp = bst.get_score(importance_type="gain")
        ranked = sorted(imp.items(), key=lambda kv: -kv[1])
        print("selection best_iter", int(bst.best_iteration), "top40 gain:", flush=True)
        for kk, vv in ranked[:40]:
            print(f"  {kk:<42} {vv:.1f}", flush=True)
        names = [kk for kk, _ in ranked[:a.select_top_k]]
        idx = [keep.index(x) for x in names]
        X = np.ascontiguousarray(Xtr[:, idx])
        Xtest = np.ascontiguousarray(Xte_raw[:, [keep_idx[i] for i in idx]])
        del sel_dtr, sel_dva, bst
    else:
        names = keep
        X = Xtr
        Xtest = np.ascontiguousarray(Xte_raw[:, keep_idx])
    print("model features", len(names), flush=True)
    qs = [float(x) for x in a.qs.split(",")]
    out = {"ta_mode": a.ta_mode, "n_features": len(names), "features": names, "variants": {}}
    print("baseline test:", mm.fmt_stats(mm.first_stats(dte, np.ones(len(dte), dtype=bool))), flush=True)
    for vname in a.variants.split(","):
        spec = VARIANTS[vname]
        print(f"\n=== {vname} {spec} ===", flush=True)
        oof, pred_te, bis, nr = run_variant(X, y, uid, fids, Xtest, dte, names, spec, a)
        print(f"  best_iters={bis} full_rounds={nr}", flush=True)
        rows = []
        for q in qs:
            thr = float(np.quantile(oof, q))
            so = mm.first_stats(dtr, oof >= thr)
            st = mm.first_stats(dte, pred_te >= thr)
            rows.append({"q": q, "thr": thr, "oof": so, "test": st})
            print(f"  q{q:.2f} thr={thr:+.3f} OOF {mm.fmt_stats(so)}", flush=True)
            print(f"                TEST {mm.fmt_stats(st)}", flush=True)
        out["variants"][vname] = {"spec": spec, "best_iters": bis, "full_rounds": nr, "thresholds": rows}
    if a.out:
        json.dump(out, open(a.out, "w"), indent=1, ensure_ascii=False,
                  default=lambda o: float(o) if hasattr(o, "item") else str(o))
        print("written", a.out, flush=True)


if __name__ == "__main__":
    main()
