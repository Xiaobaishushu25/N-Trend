// Use only the opened H05-01 15m inputs and archived proposal column.
// No matching, future labels, positions, P&L, or HTML playback.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict')
const {spawnSync}=require('node:child_process'),{createHash}=require('node:crypto')
const root=path.resolve(process.argv[2]), bin=path.resolve(process.argv[3])
const dir=path.resolve(__dirname,'zone_reference')
const load=p=>require(path.join(root,'research',p))
const Z=load('zone_q1_20261228/quality.cjs'), R=load('zone_entry02_20261227/reaction.cjs')
const C=load('zone_rc5/entry.cjs')
const observe=new Function(['kernel.cjs','observe.cjs'].map(p=>fs.readFileSync(path.join(dir,p),'utf8')).join('\n')+'\nreturn observe')()
const base=path.join(root,'outputs/q1_H05_01')
const checks=JSON.parse(fs.readFileSync(path.join(base,'sha256.json')))
function read(p) {
 const bytes=fs.readFileSync(path.join(base,p))
 assert.equal(createHash('sha256').update(bytes).digest('hex'),checks[p],p)
 return JSON.parse(bytes)
}
let probes=0,secondary=0,events=0,segments=0,frames=0,signals=0,rc5=0,ds1=0,passed=0,quality=0
const normal=x=>JSON.stringify(x)
for(const part of ['front','back'])for(const file of fs.readdirSync(path.join(base,part,'input')).filter(x=>x.endsWith('.json')).sort()){
 const {b,tick=1}=read(part+'/input/'+file)
 const original={b,frames:read(part+'/frames/'+file)}
 const bars=b.map((x,i)=>[i,...x.slice(1)])
 const run=spawnSync(bin,[],{input:normal({bars,tick}),maxBuffer:64*1024*1024})
 assert.equal(run.status,0,run.stderr.toString())
 const native=JSON.parse(run.stdout), pools=native.map(x=>x[0])
 assert.equal(pools.length,b.length-459)
 const data={b:bars.slice(0,459),tick,offset:0,first:460,planA:true,ds1:true,re1:true,z:[],broken:[],obstacles:[]}
 const evaluate=R.create(data)
 function audit(n,raw,snap,view,frame,extra,latest,event) {
   const label=part+'/'+file+' @ '+n
   assert.deepEqual(pools[n-460],original.frames[n-460][2],label+' proposals')
   const actual=native[n-460]
   for(const key of ['bands','obstacles','changes'])assert.deepEqual(actual[1][key],JSON.parse(normal(latest[key])),label+' '+key)
   assert.deepEqual(actual[1],JSON.parse(normal(latest)),label+' latest')
   assert.deepEqual(actual[2],JSON.parse(normal(event)),label+' event')
   data.b.push(bars[n-1])
   const ref=Z.automatic(original,n)
   function projected(s){return [s.z,s.broken,s.obstacles.map(a=>[a,a.core,a.weakAt])]}
   assert.equal(normal(projected(snap)),normal(projected(ref.snap)),label+' bands')
   assert.deepEqual(JSON.parse(normal(view)),JSON.parse(normal(ref.view)),label+' visible')
   data.z.push(ref.snap.z);data.broken.push(ref.snap.broken);data.obstacles.push(ref.snap.obstacles)
   const f=evaluate(n)
   const ranked=f=>f.order.map(j=>f.results[j]).map(r=>[r.z,r.state,r.reason,r.visit??null,r.valid.join(),r.entry??null,r.stop??null,!!r.visitDone])
   const forks=Object.fromEntries(Object.entries(f.probes??{}).map(([id,p])=>[id,[p.conflict,ranked(p)]]))
   const rest=ranked(f).slice(1)
   assert.deepEqual(actual[3],[rest,forks],label+' other verdicts and probes')
   probes+=Object.keys(forks).length
   secondary+=rest.length
   events+=Number(!!event)
   assert.deepEqual(JSON.parse(normal(frame)),JSON.parse(normal(f)),label+' reactions')
   const addon=C.candidate({d:{b:data.b,tick},i:n-1},k=>Z.signalSnapshot(original,k))
   const expected=addon&&{z:addon.z,route:addon.route,added:addon.added,entry:addon.p.entry,stop:addon.p.stop,band:addon.p.band}
   assert.equal(normal(extra),normal(expected),label+' rc5')
   if(extra)rc5++
   if(R.signal(f))signals++
   const m=R.top(f)?.ds1
   if(m){ds1++;if(m.pass)passed++;if(m.highQuality)quality++}
   frames++
 }
 let state
 for(let i=0;i<pools.length;i+=73){
   const chunk=pools.slice(i,i+73)
   const x=observe({b:bars.slice(0,459+i+chunk.length),tick,pools:chunk,state},audit)
   state=JSON.parse(normal(x.state))
 }
 segments++
 if(segments%10===0)console.log({segments,frames})
}
console.log({segments,frames,signals,rc5,ds1,passed,quality,secondary,probes,events})
assert.deepEqual([segments,frames,signals,rc5,ds1,passed,quality,secondary,probes,events],
 [120,67208,764,10,761,216,41,40624,10,5409])
