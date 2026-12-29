import gzip, json, os, argparse, hashlib
import numpy as np, pandas as pd

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", action="append", required=True)
    ap.add_argument("--features-file", required=True, help="JSON list of feature keys")
    ap.add_argument("--out", required=True, help="output JSON prefix")
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--top-single", type=int, default=32)
    ap.add_argument("--min-train-n", type=int, default=2000)
    ap.add_argument("--min-tradable-age", type=float, default=0.0)
    a = ap.parse_args()
    dirs = []
    for d in a.dir:
        dirs.extend([x for x in d.split(",") if x])
    feats = json.load(open(a.features_file))
    meta0 = json.load(open(os.path.join(dirs[0], "meta.json")))
    feats = [f for f in dict.fromkeys(feats) if f in meta0["feature_keys"]]
    print("features", len(feats), flush=True)
    frames = []; parts = []
    for d in dirs:
        meta = json.load(open(os.path.join(d, "meta.json")))
        keys = meta["feature_keys"]; nr = meta["n_rows"]; win = os.path.basename(os.path.normpath(d))
        raw = gzip.open(os.path.join(d, "features.f32.gz"), "rb").read()
        arr = np.frombuffer(raw, dtype=np.float32).reshape(nr, len(keys)); del raw
        idx = [keys.index(f) for f in feats]
        parts.append(arr[:, idx].copy()); del arr
        recs = []
        with gzip.open(os.path.join(d, "rows.jsonl.gz"), "rt") as f:
            for line in f:
                if not line.strip(): continue
                r = json.loads(line)
                recs.append((r.get("token"), r.get("fire_ts_ms"), r.get("pnl_pct"), win, r.get("tradable_age_sec")))
        frames.append(pd.DataFrame(recs, columns=["token", "fire_ts_ms", "pnl_pct", "window", "tradable_age_sec"]))
        print("loaded", win, nr, flush=True)
    df = pd.concat(frames, ignore_index=True); del frames
    X = np.concatenate(parts, axis=0); del parts
    mask = df.pnl_pct.notna().to_numpy()
    if a.min_tradable_age > 0:
        ta = pd.to_numeric(df["tradable_age_sec"], errors="coerce").fillna(-1).to_numpy()
        mask = mask & (ta >= a.min_tradable_age)
    df = df[mask].reset_index(drop=True); X = X[mask]
    uid = (df["window"].astype(str) + "|" + df["token"].astype(str).str.lower()).to_numpy()
    win = df["window"].astype(str).to_numpy()
    wnames = sorted(set(win.tolist()))
    wcode, _ = pd.factorize(win)
    nw = len(wnames)
    y = df.pnl_pct.to_numpy(dtype=np.float64)
    codes, uniq = pd.factorize(uid)
    nc = len(uniq)
    gcnt = np.bincount(codes, minlength=nc)
    gsum = np.bincount(codes, weights=y, minlength=nc)
    gmean = gsum / np.maximum(gcnt, 1)
    bigmask = gcnt >= 10
    # split same as xgb script: sha1(seed:uid)%100
    hmap = {}
    for u in uniq:
        hmap[u] = int(hashlib.sha1(f"{a.seed}:{u}".encode()).hexdigest()[:8], 16) % 100
    grp = np.array([hmap[u] for u in uniq])[codes]
    tr = grp < 70; va = (grp >= 70) & (grp < 85); te = grp >= 85
    print("rows", len(df), "tokens", nc, "train/valid/test", int(tr.sum()), int(va.sum()), int(te.sum()), flush=True)
    env = {f: X[:, j].astype(np.float64) for j, f in enumerate(feats)}
    del X

    def stats(sel, rowmask=None):
        if rowmask is not None:
            sel = sel & rowmask
        n = int(sel.sum())
        if n == 0:
            return None
        yy = y[sel]
        cs = codes[sel]
        cnt = np.bincount(cs, minlength=nc)
        sy = np.bincount(cs, weights=yy, minlength=nc)
        m = cnt > 0
        per = sy[m] / cnt[m]
        mm = m & bigmask
        up = float((per[bigmask[m]] - gmean[mm]).mean()) if mm.any() else float("nan")
        return dict(n=n, tokens=int(m.sum()), mean=float(yy.mean()), win=float((yy > 0).mean()),
                    med=float(np.median(yy)), up=up)

    # single condition grid
    conds = []
    qs = [0.05, 0.1, 0.25, 0.5, 0.75, 0.9, 0.95, 0.99]
    for f in feats:
        x = env[f]
        fin = np.isfinite(x)
        if fin.sum() < 1000:
            continue
        va_ = np.quantile(x[fin & tr], qs) if (fin & tr).sum() > 100 else np.quantile(x[fin], qs)
        for q, t in zip(qs, va_):
            for op in ("ge", "le"):
                sel = fin & (x >= t) if op == "ge" else fin & (x <= t)
                n = int((sel & tr).sum())
                if n < a.min_train_n:
                    continue
                st = stats(sel, tr)
                if st is None or st["tokens"] < 50:
                    continue
                score = st["mean"] + 4.0 * st["win"] + 0.3 * np.clip(st["up"], -10, 10) + 0.2 * np.log10(max(n, 10) / 1000.0)
                conds.append(dict(feature=f, op=op, thr=float(t), q=q, stat=st, score=float(score)))
    print("single conditions evaluated", len(conds), flush=True)
    # diverse top selection: top score + top mean + top win + top up ; max 2 per feature
    chosen = []
    def take(key, reverse=True, pool=None, maxn=10):
        arr = sorted(pool if pool is not None else conds, key=key, reverse=reverse)
        cnt = 0
        for c in arr:
            if any(c["feature"] == z["feature"] and c["op"] == z["op"] and abs(c["thr"] - z["thr"]) < 1e-12 for z in chosen):
                continue
            per_feat = sum(1 for z in chosen if z["feature"] == c["feature"])
            if per_feat >= 2:
                continue
            chosen.append(c); cnt += 1
            if cnt >= maxn or len(chosen) >= a.top_single:
                break
    take(lambda c: c["score"], True, maxn=a.top_single // 2)
    take(lambda c: c["stat"]["mean"], True, maxn=max(4, a.top_single // 4))
    take(lambda c: c["stat"]["win"], True, maxn=max(4, a.top_single // 4))
    take(lambda c: c["stat"]["up"], True, pool=[c for c in conds if c["stat"]["n"] >= 5000], maxn=max(4, a.top_single // 4))
    print("chosen single conditions", len(chosen), flush=True)
    # build masks for chosen
    cmasks = []
    for c in chosen:
        x = env[c["feature"]]; fin = np.isfinite(x)
        t = c["thr"]
        cmasks.append(fin & (x >= t) if c["op"] == "ge" else fin & (x <= t))

    def expr_str(idxs):
        parts = []
        for i in idxs:
            c = chosen[i]
            op = ">=" if c["op"] == "ge" else "<="
            parts.append(f"{c['feature']} {op} {c['thr']:.6g}")
        return " AND ".join(parts)

    # evaluate pairs and triples
    cands = []
    nc_sel = len(chosen)
    for i in range(nc_sel):
        for j in range(i + 1, nc_sel):
            if chosen[i]["feature"] == chosen[j]["feature"] and chosen[i]["op"] == chosen[j]["op"]:
                continue
            m = cmasks[i] & cmasks[j]
            sel = m & tr
            n = int(sel.sum())
            if n < a.min_train_n: continue
            yy = y[sel]
            mean = float(yy.mean()); winrate = float((yy > 0).mean())
            cands.append((mean + 4*winrate + 0.2*np.log10(n/1000.0), mean, winrate, n, (i, j)))
    print("pairs kept", len(cands), flush=True)
    # triples among top 22 single conditions by usage? use all 32 -> 4960 combos maybe okay; filter with pair support
    for i in range(nc_sel):
        for j in range(i + 1, nc_sel):
            if chosen[i]["feature"] == chosen[j]["feature"] and chosen[i]["op"] == chosen[j]["op"]:
                continue
            m2 = cmasks[i] & cmasks[j] & tr
            n2 = int(m2.sum())
            if n2 < a.min_train_n: continue
            for k in range(j + 1, nc_sel):
                if (chosen[i]["feature"] == chosen[k]["feature"] and chosen[i]["op"] == chosen[k]["op"]) or (chosen[j]["feature"] == chosen[k]["feature"] and chosen[j]["op"] == chosen[k]["op"]):
                    continue
                sel = m2 & cmasks[k]
                n = int(sel.sum())
                if n < a.min_train_n: continue
                yy = y[sel]
                mean = float(yy.mean()); winrate = float((yy > 0).mean())
                cands.append((mean + 4*winrate + 0.2*np.log10(n/1000.0), mean, winrate, n, (i, j, k)))
    print("pairs+triples kept", len(cands), flush=True)
    cands.sort(key=lambda x: -x[0])
    # dedupe masks & compute detailed train/test for top 400
    out = []
    seen = set()
    for score, mean, winrate, n, idxs in cands[:1500]:
        if len(out) >= 300: break
        key = tuple(sorted(idxs))
        if key in seen: continue
        seen.add(key)
        m = np.ones(len(df), dtype=bool)
        for i in idxs: m &= cmasks[i]
        st_tr = stats(m, tr); st_te = stats(m, te)
        if st_te is None or st_te["tokens"] < 20 or st_te["n"] < 200:
            continue
        wcnt = np.bincount(wcode[m], minlength=nw)
        wsum = np.bincount(wcode[m], weights=y[m], minlength=nw)
        pw = [float(wsum[i] / wcnt[i]) if wcnt[i] > 0 else None for i in range(nw)]
        out.append(dict(expr=expr_str(idxs), score=float(score), train=st_tr, test=st_te,
                        min_test_mean=float(st_te["mean"]), min_train_mean=float(st_tr["mean"]),
                        per_window=pw, windows=wnames))
    # rank: require both train/test positive; composite min of means + win
    valid = [o for o in out if o["train"]["mean"] > 0 and o["test"]["mean"] > 0]
    valid.sort(key=lambda o: -(min(o["train"]["mean"], o["test"]["mean"]) + 2.0*min(o["train"]["win"], o["test"]["win"])))
    print("\n=== TOP MINED CONJUNCTION EXPRESSIONS (train discovery / test pseudo-holdout) ===", flush=True)
    for o in valid[:40]:
        tr_, te_, pw = o["train"], o["test"], o["per_window"]
        print(f"expr: {o['expr']}", flush=True)
        print(f"  train n={tr_['n']} tok={tr_['tokens']} mean={tr_['mean']:+.2f}% win={tr_['win']:.2f} up={tr_['up']:+.2f}% | "
              f"test n={te_['n']} tok={te_['tokens']} mean={te_['mean']:+.2f}% win={te_['win']:.2f} up={te_['up']:+.2f}% | "
              f"pw={[None if x is None else round(x,2) for x in pw]}", flush=True)
    json.dump(valid, open(a.out + "-mined.json", "w"), indent=1, ensure_ascii=False)
    json.dump([{k: v for k, v in c.items() if k != 'stat'} | {"stat": c["stat"]} for c in chosen],
              open(a.out + "-single.json", "w"), indent=1, ensure_ascii=False)
    print("wrote", a.out, flush=True)

if __name__ == "__main__":
    main()
