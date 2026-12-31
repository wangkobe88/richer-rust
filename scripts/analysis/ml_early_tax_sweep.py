#!/usr/bin/env python3
"""T568：税率因子 + 扣费/税标签 + 高税代币不参与训练（XGBoost 早期买点重训/阈值细扫）。

数据：T564 新划分 13 窗（train 8 / test old4+T0）；token_tax_profiles 按 token join。
标签：原 pnl_pct 为价格比；按引擎实际扣费口径调整：
  buy_fee=(protocolFeeBps+buyTaxBps)/10000, sell_fee=(protocolFeeBps+sellTaxBps)/10000
  net_pnl = (1+pnl/100)*(1-sell_fee)/(1+buy_fee) - 1
训练：剔除 token 总税率 taxRoundTripBps > --exclude-train-tax-above-bps 的行（默认 600）。
特征：T565 top80 + 5 个税率因子键（buyTaxBps/sellTaxBps/taxRoundTripBps/isTaxToken/protocolFeeBps）。
测试主口径：同样限定 taxRoundTripBps <= --test-tax-above-bps（默认 600）；另打印全测试。
"""
import argparse, json, os, re, sys
import numpy as np
import pandas as pd
import xgboost as xgb

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ml_early_model as mm

TAX_KEYS = ["buyTaxBps", "sellTaxBps", "taxRoundTripBps", "isTaxToken", "protocolFeeBps"]

CONFIGS = [
    ("c50_base",      -50,  50, 6, 30, 0.05, 0.8, 0.7, 5.0),
    ("c200_base",     -50, 200, 6, 30, 0.05, 0.8, 0.7, 5.0),
]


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
            id2idx[int(n["nodeid"])] = len(nodes)
            nodes.append(None)
            for c in n.get("children", []):
                collect(c)

        collect(root)

        def fill(n):
            idx = id2idx[int(n["nodeid"])]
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
    with open(path, "w") as f:
        json.dump({"base_score": base_score, "features": names, "trees": trees}, f)
    return base_score, len(trees)


def tax_arrays(df, tax_map):
    n = len(df)
    buy = np.full(n, np.nan, dtype=np.float32)
    sell = np.full(n, np.nan, dtype=np.float32)
    trip = np.full(n, np.nan, dtype=np.float32)
    is_tax = np.full(n, np.nan, dtype=np.float32)
    proto = np.full(n, np.nan, dtype=np.float32)
    ok = np.zeros(n, dtype=bool)
    for i, tok in enumerate(df["token_l"].astype(str)):
        r = tax_map.get(tok.lower())
        if not r or r.get("read_status") != "ok":
            continue
        try:
            b = float(r["buy_tax_bps"]); s = float(r["sell_tax_bps"])
        except Exception:
            continue
        if not (np.isfinite(b) and np.isfinite(s) and b >= 0 and s >= 0):
            continue
        buy[i] = b; sell[i] = s; trip[i] = b + s
        it = r.get("is_tax_token")
        is_tax[i] = 1.0 if (bool(it) if it is not None else (b > 0 or s > 0)) else 0.0
        p = r.get("protocol_fee_bps")
        if p is not None:
            try:
                pf = float(p)
                if np.isfinite(pf) and pf >= 0:
                    proto[i] = pf
            except Exception:
                pass
        ok[i] = True
    return dict(buy=buy, sell=sell, trip=trip, is_tax=is_tax, proto=proto, ok=ok)


def adjust_net_labels(pnl, ta):
    """按引擎口径（买费加成本、卖费扣所得）把价格比 pnl_pct 调整为净收益%。"""
    proto_fee = np.where(np.isfinite(ta["proto"]), ta["proto"], 100.0)
    bfee = (proto_fee + np.nan_to_num(ta["buy"], nan=0.0)) / 10000.0
    sfee = (proto_fee + np.nan_to_num(ta["sell"], nan=0.0)) / 10000.0
    gross = 1.0 + pnl / 100.0
    net = (gross * (1.0 - sfee) / (1.0 + bfee) - 1.0) * 100.0
    net[~np.isfinite(pnl)] = np.nan
    return net, bfee, sfee


def extras_matrix(df, cats):
    """行级 extras：tradable_age（秒）/has + token_type one-hot。返回 (cols_dict, names)。"""
    cols = {}
    ta = pd.to_numeric(df["tradable_age_sec"], errors="coerce").to_numpy(dtype=np.float32)
    cols["row_tradable_age_sec"] = ta
    cols["row_has_tradable_age"] = np.isfinite(ta).astype(np.float32)
    tts = df["token_type"].astype(str).fillna("null").to_numpy()
    for c in cats:
        cols[f"row_token_type={c}"] = (tts == c).astype(np.float32)
    return cols


def build_selected(Xraw, keys, df, name_arrays, names, row_idx=None):
    out = np.empty((len(df), len(names)), dtype=np.float32)
    missing = []
    for j, nm in enumerate(names):
        if nm in name_arrays:
            out[:, j] = name_arrays[nm]
        elif nm in keys:
            col = Xraw[:, keys.index(nm)]
            out[:, j] = col[row_idx] if row_idx is not None else col
        else:
            missing.append(nm)
    if missing:
        raise SystemExit(f"missing features: {missing}")
    return out


def add_tax_cols(name_arrays, ta):
    name_arrays["buyTaxBps"] = ta["buy"]
    name_arrays["sellTaxBps"] = ta["sell"]
    name_arrays["taxRoundTripBps"] = ta["trip"]
    name_arrays["isTaxToken"] = ta["is_tax"]
    name_arrays["protocolFeeBps"] = ta["proto"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--train-dir", action="append", required=True)
    ap.add_argument("--test-dir", action="append", required=True)
    ap.add_argument("--feature-json", required=True)
    ap.add_argument("--tax-profiles", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--exclude-train-tax-above-bps", type=float, default=600.0)
    ap.add_argument("--test-tax-above-bps", type=float, default=600.0)
    ap.add_argument("--gross-labels", action="store_true",
                    help="不扣协议费/税（对照用）")
    ap.add_argument("--no-tax-features", action="store_true",
                    help="不加入 5 个税率特征（对照用）")
    ap.add_argument("--folds", type=int, default=4)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--rounds", type=int, default=2000)
    ap.add_argument("--nthread", type=int, default=4)
    args = ap.parse_args()
    train_dirs = [d for x in args.train_dir for d in x.split(",") if d]
    test_dirs = [d for x in args.test_dir for d in x.split(",") if d]
    os.makedirs(args.out_dir, exist_ok=True)
    tax_map = {k.lower(): v for k, v in json.load(open(args.tax_profiles))["tax"].items()}
    feat_spec = json.load(open(args.feature_json))
    top_feats = feat_spec["features"] if isinstance(feat_spec, dict) and "features" in feat_spec else feat_spec
    names = list(top_feats) + ([] if args.no_tax_features else TAX_KEYS)
    if len(set(names)) != len(names):
        raise SystemExit("duplicate feature names")

    keys0 = json.load(open(os.path.join(train_dirs[0], "meta.json")))["feature_keys"]
    Xtr_raw, dtr, keys = mm.load_early(train_dirs, ref_keys=keys0, token_age_max=60,
                                       ta_filter=False, label="train")
    Xte_raw, dte, _ = mm.load_early(test_dirs, ref_keys=keys, token_age_max=60,
                                    ta_filter=False, label="test")
    tr_ta = tax_arrays(dtr, tax_map)
    te_ta = tax_arrays(dte, tax_map)
    dtr["pnl_gross"] = dtr["pnl_pct"].copy()
    dte["pnl_gross"] = dte["pnl_pct"].copy()
    if not args.gross_labels:
        dtr["pnl_pct"], _, _ = adjust_net_labels(dtr["pnl_pct"].to_numpy(dtype=np.float64), tr_ta)
        dte["pnl_pct"], _, _ = adjust_net_labels(dte["pnl_pct"].to_numpy(dtype=np.float64), te_ta)
    print(f"train rows={len(dtr)} tokens={dtr.token.nunique()} | test rows={len(dte)} tokens={dte.token.nunique()} | features={len(names)}", flush=True)

    # 训练集：只保留税率档案 ok 且总税率 <= 阈值的 token（含全部帧）。
    keep_tr = tr_ta["ok"].copy()
    if args.exclude_train_tax_above_bps is not None and args.exclude_train_tax_above_bps >= 0:
        keep_tr &= tr_ta["trip"] <= args.exclude_train_tax_above_bps
    print(f"train filter tax<={args.exclude_train_tax_above_bps}bps: rows {len(dtr)}->{int(keep_tr.sum())} ({keep_tr.mean()*100:.1f}%), tokens {dtr.token.nunique()}->{dtr.loc[keep_tr,'token'].nunique()}", flush=True)
    tr_trip_toks = pd.Series(tr_ta["trip"]).groupby(dtr["token_l"]).first()
    print("train tax trip token dist top:", tr_trip_toks.value_counts().head(12).to_dict(), "ok_rate:", float(tr_ta["ok"].mean()), flush=True)
    cats = sorted(set(dtr["token_type"].astype(str).fillna("null").tolist()))
    keep_idx = np.where(keep_tr)[0]
    dtr = dtr.loc[keep_tr].reset_index(drop=True)
    for k in ("buy", "sell", "trip", "is_tax", "proto", "ok"):
        tr_ta[k] = tr_ta[k][keep_idx]
    tr_extra = extras_matrix(dtr, cats)
    add_tax_cols(tr_extra, tr_ta)
    X = build_selected(Xtr_raw, keys, dtr, tr_extra, names, row_idx=keep_idx)
    del Xtr_raw, tr_extra
    # 测试集保留全量；主口径按 tax<=阈值 过滤统计，另给全量。
    te_extra = extras_matrix(dte, cats)
    add_tax_cols(te_extra, te_ta)
    Xte = build_selected(Xte_raw, keys, dte, te_extra, names)
    del Xte_raw, te_extra
    test_tax_ok = te_ta["ok"] & (te_ta["trip"] <= args.test_tax_above_bps)

    y = dtr.pnl_pct.to_numpy(dtype=np.float64)
    uid = dtr.uid.to_numpy()
    fids = mm.fold_ids_for(uid, args.folds, args.seed)
    print(f"final train rows={len(dtr)} tokens={dtr.uid.nunique()} | test rows={len(dte)} tax_ok={int(test_tax_ok.sum())} ({test_tax_ok.mean()*100:.1f}%)", flush=True)

    qs = [round(0.80 + 0.01 * i, 2) for i in range(0, 19)]
    out = {"features": names, "tax_keys": [] if args.no_tax_features else TAX_KEYS,
           "folds": args.folds, "qs": qs, "configs": {},
           "train_filter_bps": args.exclude_train_tax_above_bps,
           "test_filter_bps": args.test_tax_above_bps,
           "gross_labels": bool(args.gross_labels)}
    for (cname, clo, chi, depth, mcw, eta, sub, col, lam) in CONFIGS:
        print(f"\n=== {cname} clip=[{clo},{chi}] d={depth} mcw={mcw} eta={eta} ===", flush=True)
        params = {"objective": "reg:squarederror", "eval_metric": "rmse", "eta": eta,
                  "max_depth": depth, "min_child_weight": mcw, "subsample": sub,
                  "colsample_bytree": col, "reg_lambda": lam, "tree_method": "hist",
                  "nthread": args.nthread}
        lab = np.clip(y, clo, chi)
        oof = np.full(len(y), np.nan)
        bis = []
        for f in range(args.folds):
            tr = fids != f; va = fids == f
            dmtr = xgb.DMatrix(np.ascontiguousarray(X[tr]), label=lab[tr], feature_names=names)
            dmva = xgb.DMatrix(np.ascontiguousarray(X[va]), label=lab[va], feature_names=names)
            bst = xgb.train(params, dmtr, num_boost_round=args.rounds, evals=[(dmva, "valid")],
                            early_stopping_rounds=100, verbose_eval=False)
            bi = int(bst.best_iteration); bis.append(bi)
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
            st = mm.first_stats(dte, (pred_te >= thr) & test_tax_ok)
            st_all = mm.first_stats(dte, pred_te >= thr)
            thrs.append({"q": q, "thr": thr, "oof": so, "test": st, "test_all": st_all})
            if q in (0.90, 0.93, 0.95, 0.97, 0.98):
                print(f"  q>{q:.2f} thr={thr:+.3f} | OOF {mm.fmt_stats(so)}", flush=True)
                print(f"                 TEST(tax<= {args.test_tax_above_bps:.0f}) {mm.fmt_stats(st)}", flush=True)
                print(f"                 TEST_ALL {mm.fmt_stats(st_all)}", flush=True)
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
