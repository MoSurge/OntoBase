"""Repeat each arm in a separate Windows process to sample its peak working set."""
import argparse
import ast
import ctypes as ct
from ctypes import wintypes as wt
import json
import os
from pathlib import Path
import subprocess

from regress import HERE, ROOT, compile_driver

BODY = r'''
#[test]
fn rss() {
    let mut args = env::var("ARM").unwrap().split('-').map(String::from).collect::<Vec<_>>();
    let cap = args.pop().unwrap().parse::<usize>().unwrap();
    let l2 = args.pop().unwrap() == "C1";
    let real = env::var_os("S16_REAL").unwrap();
    let root = Path::new(&real);
    let docs = read(&root.join("mrl-doc.f32"), N, l2);
    let mut qs = read(&root.join("mrl-query.f32"), 160, l2);
    qs.extend(read(Path::new(&env::var_os("S16_BLIND").unwrap()), 128, l2));
    let index = build(&docs, l2);
    let slot = index.fields().next().unwrap();
    let mask: RoaringBitmap = (0..N as u32).collect();
    for (i,q) in qs.iter().enumerate() {
        let v = FieldValue::Dense(q.clone());
        let res = run(slot, &mask, &v, cap);
        println!("top {i} {:?}",res.hits.iter().map(|v|v.0).collect::<Vec<_>>());
    }
    println!("rss-done");
    let mut wait = String::new();
    std::io::stdin().read_line(&mut wait).unwrap();
}
'''


class Counters(ct.Structure):
    _fields_ = [("cb", wt.DWORD), ("faults", wt.DWORD), ("peak", ct.c_size_t),
                ("working_set", ct.c_size_t), ("other", ct.c_size_t * 6)]


def collect(args):
    assert __debug__ and os.name == "nt"
    args.scratch = args.scratch.resolve()
    assert args.scratch.is_relative_to((ROOT / "target/s16-ann").resolve())
    args.scratch.mkdir(parents=True, exist_ok=False)
    original = ROOT / "crates/ontobase-segment/tests/sprint16_ann.rs"
    prefix, sep, _ = original.read_text(encoding="utf-8").partition("#[test]\n")
    assert sep
    prefix = prefix[:prefix.index("// Independent scalar")] + prefix[prefix.index("fn run("):]
    binary = compile_driver(args, prefix.replace(", time::Instant", "") + BODY)
    expected = {}
    for kind in ("regression", "blind"):
        for line in (HERE / (kind + ".txt")).read_text(encoding="utf-8").splitlines():
            if line.startswith("sample "):
                fields = line.split(maxsplit=10)
                key = f"{fields[1]}-{fields[3]}"
                expected.setdefault(key, {})[int(fields[2])] = ast.literal_eval(fields[-1].split("] [")[1][:-1])
    out = {}
    assert set(expected) == {f"{arm}-{i}" for arm in ("B3", "C1") for i in (0, 32, 10000)}
    psapi = ct.WinDLL("psapi", use_last_error=True)
    info = psapi.GetProcessMemoryInfo
    info.argtypes = [wt.HANDLE, ct.POINTER(Counters), wt.DWORD]
    info.restype = wt.BOOL
    for arm in sorted(expected):
        env = dict(os.environ, S16_REAL=str(ROOT/"target/phase1/sprint10/real"),
                   S16_BLIND=str(args.blind.resolve()), ARM=arm)
        with subprocess.Popen([binary, "--nocapture"], env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as child:
            rows = {}
            for line in child.stdout:
                if line.startswith("top "):
                    _, i, ids = line.split(maxsplit=2)
                    rows[int(i)] = tuple(ast.literal_eval(ids))
                if line.strip() == "rss-done":
                    break
            else:
                raise RuntimeError(arm)
            ps = Counters()
            ps.cb = ct.sizeof(ps)
            if not info(child._handle, ct.byref(ps), ps.cb):
                raise ct.WinError(ct.get_last_error())
            child.communicate("\n", timeout=30)
        assert child.returncode == 0 and ps.peak >= ps.working_set > 0
        assert len(rows) == 288 and {k:v for k,v in rows.items() if k>=32} == expected[arm]
        out[arm] = dict(current_bytes=ps.working_set, peak_bytes=ps.peak, checked=256, exit=child.returncode)
        print(arm, out[arm], flush=True)
    (args.scratch / "memory.json").write_text(json.dumps(out, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--rlibs", nargs=3)
    p.add_argument("--scratch", type=Path, required=True)
    p.add_argument("--blind", type=Path, required=True)
    collect(p.parse_args())
