import argparse, gzip, json, os, re
import numpy as np, pandas as pd

ROW_COLS = ["token", "platform", "token_type", "fire_ts_ms", "entry_price_usd", "exit_reason", "hold_sec", "pnl_pct"]

def load_window(d):
    meta = json.load(open(os.path.join(d, "meta.json")))
    keys = meta["feature_keys"]; nr = meta["n_rows"]; nk = len(keys)
    win = meta.get("window") or os.path.basename(os.path.normpath(d))
    feat = np.frombuffer(gzip.open(os.path.join(d, "features.f32.gz"), "rb").read(), dtype=np.float32).reshape(nr, nk)
    recs = []
    with gzip.open(os.path.join(d, "rows.jsonl.gz"), "rt") as f:
        for line in f:
            if line.strip():
                r = json.loads(line)
                rec = {c: r.get(c) for c in ROW_COLS}; rec["_window"] = win; recs.append(rec)
    return keys, feat, pd.DataFrame(recs)

def to_py_expr(expr):
    # comparisons bind tighter than & / | in Python: parenthesize each clause
    parts = re.split(r"\s+AND\s+", expr.strip())
    joined = ") & (".join("(" + p.strip() + ")" for p in parts)
    # simple OR fallback at top level (not used by current expressions)
    if " OR " in joined:
        or_parts = re.split(r"\s+OR\s+", expr.strip())
        joined = ") | (".join("(" + to_py_expr(p) + ")" for p in or_parts)
    return "(" + joined + ")"

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", action="append", required=True)
    ap.add_argument("--expr", action="append", default=[], help="name=expression")
    ap.add_argument("--expr-file", default=None, help="file with name=expression lines")
    ap.add_argument("--out", default=None)
    a = ap.parse_args()
    dirs = []
    for d in a.dir:
        dirs.extend([x for x in d.split(",") if x])
    exprs = []
    needed = set()
    all_exprs = list(a.expr)
    if a.expr_file:
        for line in open(a.expr_file):
            line = line.strip()
            if line and not line.startswith("#"):
                all_exprs.append(line)
    for e in all_exprs:
        name, expr = e.split("=", 1)
        py = to_py_expr(expr)
        idents = set(re.findall(r"[A-Za-z_][A-Za-z0-9_]*", py)) - {"and", "or", "not"}
        needed |= idents
        exprs.append((name, expr, py, idents))
    rows = []; wins = []
    feat_meta = None; feat_parts = []
    for d in dirs:
        keys, feat, df = load_window(d)
        if feat_meta is None:
            feat_meta = keys
            need_idx = [keys.index(k) for k in sorted(needed)]
            need_keys = sorted(needed)
        else:
            assert feat_meta == keys
            need_idx = [keys.index(k) for k in need_keys]
        rows.append(df); wins.append(feat[:, need_idx])
        del feat
    df = pd.concat(rows, ignore_index=True)
    X = np.concatenate(wins, axis=0) if len(wins) > 1 else wins[0]
    mask = df.pnl_pct.notna().to_numpy()
    df = df[mask].reset_index(drop=True); X = X[mask]
    df["_uid"] = df["_window"].astype(str) + "|" + df["token"].astype(str).str.lower()
    env = {k: X[:, i].astype(np.float64) for i, k in enumerate(need_keys)}
    y = df.pnl_pct.to_numpy(dtype=np.float64)
    uid_np = df["_uid"].to_numpy()
    win = df["_window"].astype(str).to_numpy()
    cnt = pd.Series(y).groupby(uid_np).size()
    big = set(cnt[cnt >= 10].index)
    gmean = pd.Series(y).groupby(uid_np).mean()
    base_row = float(y.mean()); base_win = float((y > 0).mean())
    print(f"universe rows={len(df)} tokens={len(gmean)} mean={base_row:.3f}% win={base_win:.3f} equal-token-mean={gmean.mean():.3f}%")
    out = {}
    for name, expr, py, _ in exprs:
        try:
            sel = eval(py, {"__builtins__": {}}, env)
            sel = np.asarray(sel, dtype=bool)
        except Exception as ex:
            print(name, "EVAL ERROR", ex, flush=True); continue
        yy = y[sel]; uu = uid_np[sel]; ww = win[sel]
        if sel.sum() == 0:
            print(f"[{name}] selected 0", flush=True); continue
        per_tok = pd.Series(yy).groupby(uu).mean()
        df_stats = pd.DataFrame({"ym": per_tok, "ymean": gmean.reindex(per_tok.index).to_numpy()})
        df_stats["up"] = df_stats.ym - df_stats.ymean
        sel_toks = set(uu)
        big_toks = sel_toks & big
        up_all = float(df_stats.up.mean())
        up_big = float(df_stats.loc[list(big_toks), "up"].mean()) if big_toks else float("nan")
        pw = []
        for w in ["w0", "w1", "w2", "w3"]:
            mw = (ww == w)
            if mw.sum() == 0:
                pw.append(f"{w}:0"); continue
            yw = yy[mw]; uw = uu[mw]
            pt = pd.Series(yw).groupby(uw).mean()
            st = pd.DataFrame({"ym": pt, "ymean": gmean.reindex(pt.index).to_numpy()})
            st["up"] = st.ym - st.ymean
            pw.append(f"{w}:n={int(mw.sum())},t={pt.size},mean={yw.mean():+.2f}%,win={(yw>0).mean():.2f},tokUplift={st.up.mean():+.2f}%")
        plat = df["platform"].astype(str).to_numpy()[sel]
        ttyp = df["token_type"].astype(str).to_numpy()[sel]
        pb = pd.Series(plat).value_counts().head(3).to_dict()
        tb = pd.Series(ttyp).value_counts().head(5).to_dict()
        print(f"  breakdown {name}: platform={pb} token_type={tb}", flush=True)
        print(f"[{name}] sel={int(sel.sum())} ({sel.mean()*100:.1f}%) tokens={per_tok.size} mean={yy.mean():+.3f}% win={(yy>0).mean():.3f} median={np.median(yy):+.2f}% equal-token-sel={per_tok.mean():+.3f}% tokUplift(all)={up_all:+.3f}% tokUplift(big)={up_big:+.3f}% | per-window: " + " | ".join(pw), flush=True)
        out[name] = {"expr": expr, "rows": int(sel.sum()), "frac": float(sel.mean()), "tokens": int(per_tok.size),
                     "mean": float(yy.mean()), "win": float((yy > 0).mean()), "median": float(np.median(yy)),
                     "equal_token_sel_mean": float(per_tok.mean()),
                     "tok_uplift_all": up_all, "tok_uplift_big": up_big, "per_window": pw,
                     "platforms": {str(k): int(v) for k, v in pb.items()},
                     "token_types": {str(k): int(v) for k, v in tb.items()}}
    if a.out:
        json.dump(out, open(a.out, "w"), indent=1, ensure_ascii=False)

if __name__ == "__main__":
    main()
