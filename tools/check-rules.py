import json
import random
import re
import subprocess
import tempfile
import textwrap
from pathlib import Path

U64_MAX = (1 << 64) - 1

LEAN_RUNNER = """
def statusName : core.Status → String
  | .regressed => "regressed"
  | .improved => "improved"
  | .unchanged => "unchanged"
  | .added => "added"
  | .removed => "removed"

def statusRank : core.Status → Nat
  | .regressed => 0
  | .improved => 1
  | .unchanged => 2
  | .added => 3
  | .removed => 4

def insertBase (e : core.Entry) :
    List ((String × String) × List core.Entry × List core.Entry) →
    List ((String × String) × List core.Entry × List core.Entry)
  | [] => [((e.path, e.key), [e], [])]
  | (k, bs, hs) :: rest =>
    if e.path == k.1 && e.key == k.2 then (k, bs ++ [e], hs) :: rest
    else if e.path < k.1 || (e.path == k.1 && e.key < k.2) then
      ((e.path, e.key), [e], []) :: (k, bs, hs) :: rest
    else (k, bs, hs) :: insertBase e rest

def insertHead (e : core.Entry) :
    List ((String × String) × List core.Entry × List core.Entry) →
    List ((String × String) × List core.Entry × List core.Entry)
  | [] => [((e.path, e.key), [], [e])]
  | (k, bs, hs) :: rest =>
    if e.path == k.1 && e.key == k.2 then (k, bs, hs ++ [e]) :: rest
    else if e.path < k.1 || (e.path == k.1 && e.key < k.2) then
      ((e.path, e.key), [], [e]) :: (k, bs, hs) :: rest
    else (k, bs, hs) :: insertHead e rest

def rowIdent (row : core.Row) : String × String :=
  match row.head, row.base with
  | some e, _ => (e.path, e.key)
  | none, some e => (e.path, e.key)
  | none, none => ("", "")

def rowDelta (row : core.Row) : Int :=
  Int.ofNat (core.entryHeartbeats row.head) - Int.ofNat (core.entryHeartbeats row.base)

def rowBefore (a b : core.Row) : Bool :=
  let ra := statusRank a.status
  let rb := statusRank b.status
  if ra != rb then ra < rb
  else
    let da := rowDelta a
    let db := rowDelta b
    if da != db then db < da
    else
      let ia := rowIdent a
      let ib := rowIdent b
      if ia.1 != ib.1 then ia.1 < ib.1 else ia.2 < ib.2

def insertRow (r : core.Row) : List core.Row → List core.Row
  | [] => [r]
  | x :: xs => if rowBefore r x then r :: x :: xs else x :: insertRow r xs

def optNatJson : Option core.Entry → String
  | none => "null"
  | some e => toString e.heartbeats

def rowJson (row : core.Row) : String :=
  let (path, key) := rowIdent row
  s!"\\{\\"Path\\":\\"{path}\\",\\"Key\\":\\"{key}\\",\\"Status\\":\\"{statusName row.status}\\","
    ++ s!"\\"BaseHeartbeats\\":{optNatJson row.base},\\"HeadHeartbeats\\":{optNatJson row.head},"
    ++ s!"\\"DeltaHeartbeats\\":{rowDelta row}}"

def parseEntry (line : String) : core.Entry :=
  match line.splitOn "\\t" with
  | [path, key, hb] => { path, key, heartbeats := hb.toNat! }
  | _ => { path := "", key := "", heartbeats := 0 }

def main (args : List String) : IO Unit := do
  let lines ← IO.FS.lines (System.FilePath.mk args.head!)
  let mut idx := 0
  while idx < lines.size do
    let header := lines[idx]!.splitOn "\\t"
    idx := idx + 1
    let a := header[0]!.toNat!
    let r := header[1]!.toNat!
    let limit := header[2]!.toNat?
    let nb := header[3]!.toNat!
    let nh := header[4]!.toNat!
    let mut base : List core.Entry := []
    for _ in [0:nb] do
      base := base ++ [parseEntry lines[idx]!]
      idx := idx + 1
    let mut head : List core.Entry := []
    for _ in [0:nh] do
      head := head ++ [parseEntry lines[idx]!]
      idx := idx + 1
    let grouped := head.foldl (fun acc e => insertHead e acc)
      (base.foldl (fun acc e => insertBase e acc) [])
    let pairs := grouped.map Prod.snd
    let rows := core.matchFiles pairs a r
    let summary := core.summarize rows
    let flatSummary := core.summarize (core.matchEntries base head a r)
    if summary != flatSummary then
      throw <| IO.userError "grouped and flat summaries differ"
    let over := core.addedOver rows limit
    let exitCode := if core.gateFailed summary over then 253 else 0
    let sorted := (rows.filter (fun row => row.status != .unchanged)).foldl
      (fun acc row => insertRow row acc) []
    let cmds := String.intercalate "," (sorted.map rowJson)
    let summaryJson :=
      s!"\\{\\"Regressed\\":{summary.regressed},\\"Improved\\":{summary.improved},"
        ++ s!"\\"Unchanged\\":{summary.unchanged},\\"Added\\":{summary.added},"
        ++ s!"\\"Removed\\":{summary.removed},\\"AddedOverThreshold\\":{over},"
        ++ s!"\\"BaseHeartbeats\\":{summary.baseHeartbeats},"
        ++ s!"\\"HeadHeartbeats\\":{summary.headHeartbeats}}"
    let thresholdsJson :=
      s!"\\{\\"RelativeThresholdPercent\\":{r},\\"AbsoluteThresholdHeartbeats\\":{a},"
        ++ s!"\\"AddedThresholdHeartbeats\\":{(limit.map toString).getD "null"}}"
    IO.println s!"\\{\\"ExitCode\\":{exitCode},\\"Summary\\":{summaryJson},\\"Thresholds\\":{thresholdsJson},\\"Commands\\":[{cmds}]}"
"""


def run(args, **kwargs):
    return subprocess.run(
        args, check=True, text=True, capture_output=True, **kwargs
    ).stdout


def strip_theorems(source):
    kept = []
    skipping = False
    for line in source.splitlines():
        if re.match(r"^theorem\s+", line):
            skipping = True
        elif re.match(r"^(?:inductive|def|structure|end)\b", line):
            skipping = False
        if not skipping:
            kept.append(line)
    return "\n".join(kept) + "\n"


def build_profile(entries):
    files = {}
    order = []
    for path, key, heartbeats in entries:
        if path not in files:
            files[path] = []
            order.append(path)
        line = len(files[path]) * 2 + 1
        files[path].append(
            {
                "Key": key,
                "Kind": "declaration",
                "Names": [key],
                "Range": {
                    "Start": {"Line": line, "Column": 0},
                    "End": {"Line": line + 1, "Column": 0},
                },
                "Heartbeats": heartbeats,
                "ElapsedNs": 0,
                "HasErrors": False,
            }
        )
    return {
        "SchemaVersion": 2,
        "Tool": {"Name": "leanwake", "Version": "0.2.1"},
        "Toolchain": "Lean (version 4.35.0, Release)",
        "Conditions": {"Async": False, "Detail": "none"},
        "Files": [
            {
                "Path": path,
                "Module": "Fixture",
                "SourceSha256": "unused",
                "HasErrors": False,
                "ImportElapsedNs": 0,
                "Commands": files[path],
            }
            for path in order
        ],
    }


def generate_cases():
    cases = [
        ([], [], 1000, 1),
        ([("A.lean", "k0", 0)], [("A.lean", "k0", 0)], 0, 0),
        ([("A.lean", "k0", 0)], [("A.lean", "k0", 1)], 0, U64_MAX),
        ([("A.lean", "k0", 1)], [("A.lean", "k0", 0)], 0, U64_MAX),
        ([("A.lean", "k0", 100)], [("A.lean", "k0", 101)], 0, 1),
        ([("A.lean", "k0", 100)], [("A.lean", "k0", 102)], 0, 1),
        ([("A.lean", "k0", 101)], [("A.lean", "k0", 102)], 0, 1),
        ([("A.lean", "k0", 101)], [("A.lean", "k0", 103)], 0, 1),
        ([("A.lean", "k0", 100_000)], [("A.lean", "k0", 101_000)], 1000, 1),
        ([("A.lean", "k0", 100_000)], [("A.lean", "k0", 101_001)], 1000, 1),
        ([("A.lean", "k0", 0)], [("A.lean", "k0", U64_MAX)], 0, 1),
        ([("A.lean", "k0", U64_MAX)], [("A.lean", "k0", 0)], 0, 1),
        ([("A.lean", "k0", U64_MAX // 2)], [("A.lean", "k0", U64_MAX)], 0, U64_MAX),
        ([("A.lean", "k0", U64_MAX // 2)], [("A.lean", "k0", U64_MAX)], 0, 99),
        (
            [
                ("A.lean", "k0", U64_MAX),
                ("B.lean", "k1", U64_MAX),
                ("C.lean", "k2", U64_MAX),
            ],
            [
                ("C.lean", "k2", U64_MAX),
                ("B.lean", "k1", U64_MAX - 2000),
                ("A.lean", "k0", U64_MAX),
                ("D.lean", "k3", U64_MAX),
            ],
            1000,
            0,
        ),
        (
            [("A.lean", "onlyBase", 500), ("B.lean", "shared", 1000)],
            [("B.lean", "shared", 2500), ("C.lean", "onlyHead", 700)],
            1000,
            1,
        ),
    ]
    rng = random.Random(20261223)
    paths = ["A.lean", "B.lean", "Sub/C.lean", "Sub/D.lean"]
    keys = [f"k{i}" for i in range(8)]
    universe = [(p, k) for p in paths for k in keys]
    interesting_hb = [
        0,
        1,
        2,
        99,
        100,
        101,
        102,
        103,
        999,
        1000,
        1001,
        100_000,
        101_000,
        101_001,
        U64_MAX // 2,
        U64_MAX - 1,
        U64_MAX,
    ]
    thresholds_a = [0, 1, 10, 100, 1000, 50_000, U64_MAX]
    thresholds_r = [0, 1, 2, 5, 50, 99, 100, U64_MAX]
    while len(cases) < 120:
        base_ids = rng.sample(universe, rng.randint(0, 14))
        head_ids = rng.sample(universe, rng.randint(0, 14))
        rng.shuffle(base_ids)
        rng.shuffle(head_ids)

        def pick_hb():
            if rng.random() < 0.65:
                return rng.choice(interesting_hb)
            return rng.randint(0, 500_000)

        base = [(p, k, pick_hb()) for p, k in base_ids]
        head = [(p, k, pick_hb()) for p, k in head_ids]
        cases.append((base, head, rng.choice(thresholds_a), rng.choice(thresholds_r)))
    limits = [None, 0, 1, 100, 1000, 500_000, U64_MAX]
    return [(*case, rng.choice(limits)) for case in cases]


def check_differential(directory, expected):
    binary = Path("target/debug/leanwake")
    if not binary.exists():
        subprocess.run(["cargo", "build", "--bin", "leanwake"], check=True)
    cases = generate_cases()
    assert len(cases) >= 100
    cases_file = directory / "cases.tsv"
    lines = []
    for base, head, a, r, limit in cases:
        lines.append(
            f"{a}\t{r}\t{'-' if limit is None else limit}\t{len(base)}\t{len(head)}"
        )
        for path, key, hb in base:
            lines.append(f"{path}\t{key}\t{hb}")
        for path, key, hb in head:
            lines.append(f"{path}\t{key}\t{hb}")
    cases_file.write_text("\n".join(lines) + "\n")
    driver = directory / "Differential.lean"
    driver.write_text(expected + "\n" + LEAN_RUNNER)
    lean_out = run(["lean", "--run", str(driver), str(cases_file)])
    lean_results = [json.loads(line) for line in lean_out.splitlines() if line.strip()]
    assert len(lean_results) == len(cases), (len(lean_results), len(cases))
    base_file = directory / "base.json"
    head_file = directory / "head.json"
    for index, ((base, head, a, r, limit), lean_res) in enumerate(
        zip(cases, lean_results)
    ):
        base_file.write_text(json.dumps(build_profile(base)))
        head_file.write_text(json.dumps(build_profile(head)))
        proc = subprocess.run(
            [
                str(binary),
                "profile",
                "compare-profiles",
                "--base-profile",
                f"file://{base_file}",
                "--head-profile",
                f"file://{head_file}",
                "--absolute-threshold-heartbeats",
                str(a),
                "--relative-threshold-percent",
                str(r),
                *(
                    []
                    if limit is None
                    else ["--added-threshold-heartbeats", str(limit)]
                ),
            ],
            check=False,
            text=True,
            capture_output=True,
        )
        assert proc.returncode == lean_res["ExitCode"], (
            index,
            proc.returncode,
            lean_res["ExitCode"],
            proc.stderr,
        )
        rust_res = json.loads(proc.stdout)
        for cmd in rust_res["Commands"]:
            cmd.pop("Range", None)
        expected_json = {
            "Summary": lean_res["Summary"],
            "Thresholds": lean_res["Thresholds"],
            "Commands": lean_res["Commands"],
        }
        assert rust_res == expected_json, (index, rust_res, expected_json)
    return len(cases)


def main():
    source = Path("src/rules.rs").read_text()
    body = textwrap.dedent(source.split('r#"\n', 1)[1].split('"#', 1)[0]).strip()
    workspace = Path(".leanfran/rust/workspace")
    embed = workspace / "LeanRustGen/Embed"
    modules = list(embed.glob("leanwake/*/core.lean"))
    assert len(modules) == 1, "expected one comparison module"
    expected = f"import Std\nnamespace core\n\n{body}\n\nend core\n"
    assert modules[0].read_text() == expected, "embedded Lean and extracted Lean differ"
    subprocess.run(
        ["lake", "-d", workspace, "build", "LeanRustEmbed", "--wfail"], check=True
    )
    subprocess.run(
        [
            "leankeel",
            "--output",
            "text",
            "source",
            "check-source",
            "--config",
            "leankeel.toml",
            "--paths",
            embed,
        ],
        check=True,
    )
    scratch = Path("target")
    scratch.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rules-", dir=scratch) as directory:
        directory = Path(directory).resolve()
        theorems = re.findall(r"^theorem\s+(\S+)", body, re.MULTILINE)
        audit = directory / "Audit.lean"
        audit.write_text(
            expected
            + "\n"
            + "\n".join(f"#print axioms core.{name}" for name in theorems)
            + "\n"
        )
        output = run(["lean", str(audit)])
        assert "warning:" not in output, output
        declarations = re.findall(
            r"'core\.([^\s']+)' (?:depends on axioms: \[([^\]]*)\]|does not depend on any axioms)",
            output,
        )
        assert len(declarations) == len(theorems), output
        allowed = {"propext", "Classical.choice", "Quot.sound"}
        for name, axioms in declarations:
            assert set(filter(None, map(str.strip, axioms.split(",")))) <= allowed, (
                name,
                axioms,
            )
        broken_defs = directory / "BrokenDefs.lean"
        broken_defs.write_text(
            strip_theorems(
                expected.replace("else .unchanged", "else .invalidVariant", 1)
            )
        )
        broken_check = subprocess.run(
            ["lean", str(broken_defs)], check=False, text=True, capture_output=True
        )
        assert broken_check.returncode != 0, (
            "invalid definition was not rejected by definition check"
        )
        mutations = {
            "classification": expected.replace("else .unchanged", "else .regressed", 1),
            "file conservation": expected.replace(
                "files.flatMap (fun (bs, hs) => matchEntries bs hs a r)",
                "files.tail.flatMap (fun (bs, hs) => matchEntries bs hs a r)",
                1,
            ),
            "key matching": expected.replace(
                "if sameKey base h then (some h, hs)",
                "if base.path == h.path then (some h, hs)",
                1,
            ),
            "row classification": expected.replace(
                "| none => .removed",
                "| none => .added",
                1,
            ),
            "added gate": expected.replace(
                "decide (limit < head.heartbeats)",
                "decide (limit ≤ head.heartbeats)",
                1,
            ),
            "summary accumulation": expected.replace(
                "baseHeartbeats := s.baseHeartbeats + entryHeartbeats row.base",
                "baseHeartbeats := s.baseHeartbeats",
                1,
            ),
        }
        for name, mutant_source in mutations.items():
            assert mutant_source != expected, f"mutation did not change {name}"
            defs_only = strip_theorems(mutant_source)
            assert "theorem " not in defs_only
            defs_file = directory / "Definitions.lean"
            defs_file.write_text(defs_only)
            defs_result = subprocess.run(
                ["lean", str(defs_file)], check=False, text=True, capture_output=True
            )
            assert defs_result.returncode == 0, (
                f"definitions failed for {name}: {defs_result.stdout}"
            )
            assert "warning:" not in defs_result.stdout, defs_result.stdout
            mutant = directory / "Mutant.lean"
            mutant.write_text(mutant_source)
            rejected = subprocess.run(
                ["lean", str(mutant)], check=False, text=True, capture_output=True
            )
            assert rejected.returncode != 0, f"incorrect {name} was accepted"
            assert "error:" in rejected.stdout, rejected.stdout
        differential_cases = check_differential(directory, expected)
        print(
            f"Checked {len(theorems)} theorems, "
            f"rejected {len(mutations)} mutations, "
            f"and verified {differential_cases} differential cases"
        )


if __name__ == "__main__":
    main()
