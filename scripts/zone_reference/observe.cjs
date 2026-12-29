// Kept separate from the generated kernel. Input prices and all analytic
// levels are ticks. There is no account, position, fill or broker interface.
function obstacle(a) { return [Array.from(a), a.core, a.weakAt ?? null] }
function restore([a, core, weak]) {
    Object.defineProperty(a, 'core', {value: core})
    if (weak) a.weakAt = weak
    return a
}
function observe(input, audit) {
    const {b, tick, pools, state} = input
    const first = b.length - pools.length + 1
    if (first < 460 || (state?.through ?? 459) !== first - 1) throw Error('bad Q1 prefix')
    let prev = state?.prev
    const qualified = new Map(state?.qualified)
    const db = {b, frames: []}
    // D-S1 walks back over unchanged price edges. Store only change points,
    // expanding references (not copies of every band) for indexed lookups.
    const runs = state?.runs ?? []
    const z = [], broken = []
    for (let i=0; i<runs.length; i++) {
        const [start,ordinary,anchors] = runs[i]
        const end = runs[i+1]?.[0] ?? first
        if (start !== z.length+460 || end <= start || end > first) throw Error('bad Q1 run')
        for (let n=start; n<end; n++) { z.push(ordinary); broken.push(anchors) }
    }
    if (z.length !== first-460) throw Error('incomplete Q1 runs')
    let lastRun = runs.length && JSON.stringify(runs.at(-1).slice(1))
    const data = {
        b, tick, first:460, offset:0, planA:true, ds1:true, re1:true,
        visits:new Map(state?.visits), through:first-1,
        z, broken, obstacles:[]
    }
    if (state) data.obstacles[first-461] = state.obstacles.map(restore)
    const evaluate = Reaction02.create(data)
    const events = []
    let latest, signature = state?.signature
    for (let n = first; n <= b.length; n++) {
        const j = n-460
        db.frames[j] = [null,null,pools[n-first]]
        const scale = rangesAt(b,n), v = scale[n-1]
        const raw = selectBands(db,n,advance(db,n,prev,v,scale),prev?.view ?? [],v,true)
        prev = {records:raw.records, view:raw.view, serial:raw.serial}
        const {snap,view,changes} = qualify(raw,n,qualified)
        const currentRun = JSON.stringify([snap.z,snap.broken])
        if (lastRun !== currentRun) {
            runs.push([n,snap.z,snap.broken])
            lastRun = currentRun
        }
        data.z.push(snap.z)
        data.broken.push(snap.broken)
        data.obstacles[j] = snap.obstacles
        const frame = evaluate(n)
        const primary = Reaction02.top(frame)
        const signal = Reaction02.signal(frame)
        const rc = candidate({d:{b,tick}, i:n-1}, k=>({z:data.z[k-460],broken:data.broken[k-460]}))
        const rc5 = rc && {z:rc.z, route:rc.route, added:rc.added, entry:rc.p.entry, stop:rc.p.stop, band:rc.p.band}
        const bands = view.map(({id,s,e,role,slot,broken,pass,hits,before,visits,confirmed,switched}) =>
            ({id,s,e,role,slot,broken,pass,hits,before,visits,confirmed,switched}))
        const verdict = primary && {
            z:primary.z, direction:primary.dir, visit:primary.visit, kind:primary.kind,
            state:primary.state, reason:primary.reason, tags:primary.valid, accepted:!!signal,
            entry:primary.entry, stop:primary.stop, ds1:primary.ds1, advanceVeto:primary.advanceVeto
        }
        latest = {n,bands,obstacles:snap.obstacles.map(obstacle),changes,verdict,conflict:!!frame.conflict,rc5}
        const key = JSON.stringify(bands.map(x=>[x.id,x.slot,x.role,x.e,x.broken]))
        if (key !== signature || signal || primary?.ds1 || primary?.advanceVeto || rc5 || frame.conflict)
            events.push({n, bands:bands.map(x=>[x.id,x.slot,x.role,x.e,x.broken??null]),verdict,rc5,conflict:!!frame.conflict})
        signature = key
        if (audit) audit(n,raw,snap,view,frame,rc5,latest,events.at(-1)?.n===n ? events.at(-1) : null)
        delete db.frames[j]
        delete data.obstacles[j-1]
    }
    return {latest, events, state:{through:b.length,prev,signature,qualified:[...qualified],
        visits:[...data.visits],runs,obstacles:latest.obstacles}}
}
