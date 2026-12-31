"use strict";
const fs=require("fs"), zlib=require("zlib"), readline=require("readline"), path=require("path");
const ids=JSON.parse(fs.readFileSync("/home/ubuntu/v63-15win-ids.json","utf8"));
const fmt=t=>{ const d=new Date(t); const p=n=>String(n).padStart(2,"0"); return d.getUTCFullYear()+p(d.getUTCMonth()+1)+p(d.getUTCDate())+"t"+p(d.getUTCHours())+p(d.getUTCMinutes())+p(d.getUTCSeconds())+"000z"; };
const cacheDir=x=>`/home/ubuntu/richer-rust/data/tick-cache/backtest/win-${fmt(new Date(x.a))}_${fmt(new Date(x.b))}`;
const map=new Map();
function walletOf(line){
  let i=line.indexOf('"sender_address":"');
  if(i>=0){ const w=line.slice(i+18,i+60); if(w && w!=="null" && w.startsWith("0x")) return w; }
  i=line.indexOf('"trader_address":"');
  if(i>=0){ const w=line.slice(i+18,i+60); if(w && w!=="null" && w.startsWith("0x")) return w; }
  return "";
}
(async()=>{
for(const x of ids){
  const dir=cacheDir(x);
  for(const plat of ["flap","fourmeme"]){
    const f=path.join(dir,plat+".jsonl.gz"); if(!fs.existsSync(f)) continue;
    const rl=readline.createInterface({input:fs.createReadStream(f,{highWaterMark:1<<20}).pipe(zlib.createGunzip())});
    for await (const line of rl){
      const kb=line.indexOf('"bnb_amount":'); if(kb<0) continue;
      const bnb=Number(line.slice(kb+13,line.indexOf(",",kb)));
      if(!(bnb>=0.001)) continue;
      const ib=line.indexOf('"block_time":"'); if(ib<0) continue;
      const bt=line.slice(ib+14,ib+34); // 2026-12-05T03:19:37
      const ts=Date.parse(bt+"Z"); if(!Number.isFinite(ts)) continue;
      const w=walletOf(line); if(!w) continue;
      const wl=w.toLowerCase();
      const cur=map.get(wl); if(cur===undefined || ts<cur) map.set(wl,ts);
    }
  }
  console.log("done",x.g,"wallets",map.size);
}
const out={generatedAt:new Date().toISOString(),source:"own tick data 15 windows (2026-12-05..2026-12-30) wallet firstSeenMs (dust>=0.001)",wallets:Object.fromEntries([...map.entries()].sort())};
fs.writeFileSync("/tmp/wallet-first-seen.json", JSON.stringify(out));
console.log("wrote",map.size);
})();
