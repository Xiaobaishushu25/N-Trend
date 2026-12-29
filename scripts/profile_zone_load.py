"""Sample the isolated Rust load test and verify it spawns no processes (requires psutil)."""
from pathlib import Path
import subprocess
import tempfile
import sys
import time
import psutil

exe = Path(sys.argv[1]).resolve(strict=True)
case = "zone_all_symbols_concurrent"
args = [str(exe), case, "--ignored", "--test-threads=1", "--nocapture"]
with tempfile.TemporaryFile() as out, psutil.Popen(args, stdout=out, stderr=subprocess.STDOUT) as process:
    peak = parent = children = concurrent = 0
    while process.poll() is None:
        try:
            workers = process.children()
            x = process.memory_info().rss
            y = sum(w.memory_info().rss for w in workers)
            peak = max(peak, x + y)
            parent = max(parent, x)
            children = max(children, y)
            concurrent = max(concurrent, len(workers))
        except psutil.NoSuchProcess:
            pass
        time.sleep(.01)
    out.seek(0)
    log = out.read().decode(errors='replace')
    print(log)
    if process.returncode or "1 passed" not in log:
        raise SystemExit("Load test failed or not present")
    print(f"RSS sampled bytes: total={peak}, test={parent}, children={children}, concurrent={concurrent}")
    if concurrent:
        raise SystemExit("Unexpected child process in native analysis")
