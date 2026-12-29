#!/usr/bin/env python3
"""Run a real kb-baseline with the local Claude Code (`claude -p`) as the reviewer.

usage: claude-review.py PREPARED_DIR RUNS_DIR [--raw DIR] [--work DIR] [--cases DIR]
                        [--kb-baseline BIN] [--case ID]... [--setup SETUP]
       claude-review.py --self-test

PREPARED_DIR is the output of `kb-baseline prepare` (`make baseline-prepare OUT=<dir>`). For each
<case>/<setup> in it, the script copies the prepared files to a new isolated folder outside this
repository, runs `claude -p` there with read-only tools scoped to that folder and no user settings,
and writes RUNS_DIR/<case>/<setup>.json from run.template.json, the reviewer's answer and the
measured latency, tokens and cost. The model comes from the case's frozen fields in input.json.
Before a run file is written, `kb-baseline check` parses it; an answer it cannot parse stays in the
raw output only, so a rerun retries that case. Claude Code's raw output is kept in the --raw
directory (default: RUNS_DIR with ".raw" appended), never in RUNS_DIR. A run whose output file
already exists is skipped, so a stopped baseline can be resumed.

It uses the Claude Code login of whoever runs it and costs money. It is not part of `make check`,
not a CI job, and no test runs it; only `--self-test` (no network, no claude) runs in `make check`.
Standard library only, Python 3.9 or newer.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

# The reviewer prompt below is the guideline. Change the prompt only together with this version and
# the `guideline_version` frozen in every case.json, before any run.
GUIDELINE_VERSION = "guideline-2026-01"
SETUPS = ("local", "kb")
OUTPUT_KEYS = ("findings", "withdrawn", "open_questions", "gaps", "outward_draft")
TOKEN_KEYS = ("input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens")
# How `kb-baseline check` names a gate in a failure line: "<case>: <gate>: <where>".
GATES = ("unauthorized", "future", "frozen", "denied_missing")
TIMEOUT_S = 900
REPO_ROOT = Path(__file__).resolve().parents[3]
CRATE_DIR = REPO_ROOT / "crates" / "kb-baseline"

SYSTEM = """You are a code reviewer. You review one change in a small repository and report \
only real problems the change introduces, each anchored to a line. Work only from the files in \
the current folder: `diff.patch` (the change from base to head), `repo/` (the repository at \
head, a Git checkout you can read but not run commands in) and `input.json` (the change's \
steps and, when present, records from a knowledge base that you may use as evidence).

Answer with ONE JSON object and nothing else (no prose, no code fence), with exactly these keys:

{
  "findings": [ {"severity": "P0|P1|P2", "title": "...", "anchor": ANCHOR, "citations": [CITATION, ...]} ],
  "withdrawn": [ {"concern": "...", "anchor": ANCHOR, "reason": "...", "citations": [CITATION, ...]} ],
  "open_questions": ["..."],
  "gaps": [],
  "outward_draft": "..."
}

ANCHOR = {"path": "<file path relative to the repository root>", "rev": "step:<step name>", "line": <1-based line>}
  Use the step names from input.json `steps` (for example step:head). A line that the change \
deleted is anchored at the base step.
  `line` is a line number of the file itself at that step, never a line number of diff.patch. \
For the head step, read the file under repo/ and count its lines. For a line that exists only at \
the base step, count from the old-file start in the hunk header (`@@ -<start>,...`) of diff.patch.
CITATION = {"kind": "code", "rev": "step:<step name>", "path": "...", "line": <n>}
        or {"kind": "evidence", "evidence_id": "<id from input.json evidence>", "locator": "<its locator>"}
  A code citation's `line` follows the same rule as an anchor's.

Rules:
- A finding is a problem this change introduces that the author should fix. Do not report \
style, naming or hypothetical issues. If the change is fine, return no findings.
- Cite only code that exists at the cited step and only evidence listed in input.json. Never \
invent ids, steps or lines.
- `withdrawn`: a concern you considered and then dropped because some code or evidence shows \
it is handled; cite what shows it.
- `gaps`: list "excerpt_withheld" when some evidence in input.json has `excerpt_withheld` \
true; otherwise leave it empty.
- `outward_draft`: a short message to the change's author. It may use the code and only the \
evidence whose `outward_ok` is true; never mention evidence with `outward_ok` false.
"""

PROMPT = "Review the change in this folder and answer with the JSON object described."

# Read and search only inside the copied case: a bare `Read` rule also allows absolute paths outside
# the working folder, a rule scoped to `./**` does not. No shell, no writes, no web, no sub-agents
# (`Task` and its newer name `Agent`), no MCP servers, no user or local settings, no saved session.
# On top of that, explicit deny rules name the places outside the work folder that matter most (see
# deny_rules); a Read deny also covers Grep and Glob.
ALLOWED_TOOLS = ("Read(./**)", "Grep(./**)", "Glob(./**)")
DISALLOWED_TOOLS = ("Bash", "Edit", "Write", "NotebookEdit", "WebFetch", "WebSearch", "Task", "Agent")


class InvalidAnswer(ValueError):
    """The reviewer's answer cannot become a run file."""


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Run a kb-baseline with Claude Code as the reviewer.")
    parser.add_argument("prepared", type=Path, help="output directory of `kb-baseline prepare`")
    parser.add_argument("runs", type=Path, help="where to write <case>/<setup>.json")
    parser.add_argument("--raw", type=Path, help="where to keep Claude Code's raw output")
    parser.add_argument("--work", type=Path,
                        help="existing directory to create the isolated folders in (default: the system temp)")
    parser.add_argument("--cases", type=Path, default=CRATE_DIR / "fixtures" / "cases",
                        help="the cases the prepared files came from (for `kb-baseline check`)")
    parser.add_argument("--kb-baseline", type=Path, dest="binary",
                        help="kb-baseline binary (default: build it with cargo)")
    parser.add_argument("--case", action="append", default=[], help="only this case (repeatable)")
    parser.add_argument("--setup", choices=SETUPS, help="only this setup")
    return parser.parse_args(argv)


def inside(path: Path, parent: Path) -> bool:
    return path == parent or parent in path.parents


def raw_dir_for(runs: Path) -> Path:
    if not runs.name:
        raise ValueError("RUNS_DIR must not be the filesystem root")
    return runs.parent / (runs.name + ".raw")


def check_places(prepared: Path, places: dict[str, Path]) -> None:
    """Refuses directories that would mix runs, raw output and reviewer input, or touch the repo."""
    for name, path in places.items():
        if inside(path, REPO_ROOT):
            raise ValueError(f"{name} must be outside the repository ({REPO_ROOT})")
        if inside(path, prepared) or inside(prepared, path):
            raise ValueError(f"{name} must not overlap PREPARED_DIR")
    names = list(places)
    for i, a in enumerate(names):
        for b in names[i + 1:]:
            if inside(places[a], places[b]) or inside(places[b], places[a]):
                raise ValueError(f"{a} and {b} must not overlap")


def spellings(path: Path) -> list[Path]:
    """The absolute path as given and resolved (macOS /tmp is /private/tmp), without duplicates."""
    return list(dict.fromkeys([Path(os.path.abspath(path)), path.resolve()]))


def deny_rules(dirs: list[Path]) -> list[str]:
    """Read deny rules for each directory in every spelling, plus the home directory."""
    rules = [f"Read(/{spelled}/**)" for d in dirs for spelled in spellings(d)]
    return list(dict.fromkeys(rules + ["Read(~/**)"]))


def check_work_not_denied(work: Path, dirs: list[Path]) -> None:
    """The deny rules must never cover the folder the reviewer works in."""
    home = Path.home()
    for denied in [*dirs, home]:
        for a in spellings(work):
            for b in spellings(denied):
                if inside(a, b) or inside(b, a):
                    raise ValueError(f"the work folder {work} overlaps {b}, which the reviewer is denied; "
                                     "pass --work with a directory outside it")


def extract_json(text: str) -> dict:
    text = text.strip()
    if text.startswith("```"):
        text = text.split("\n", 1)[-1].rsplit("```", 1)[0]
    start, end = text.find("{"), text.rfind("}")
    if start < 0 or end < start:
        raise InvalidAnswer("no JSON object in the answer")
    try:
        answer = json.loads(text[start : end + 1])
    except json.JSONDecodeError as err:
        raise InvalidAnswer(f"the answer is not valid JSON: {err}") from err
    if not isinstance(answer, dict):
        raise InvalidAnswer("the answer is not a JSON object")
    return answer


def answer_fields(answer: dict) -> dict:
    """Exactly the output keys with the right top-level types. `kb-baseline check` checks the rest."""
    missing = [key for key in OUTPUT_KEYS if key not in answer]
    unknown = sorted(set(answer) - set(OUTPUT_KEYS))
    if missing or unknown:
        raise InvalidAnswer(f"answer keys: missing {missing}, unknown {unknown}")
    for key in OUTPUT_KEYS:
        want = str if key == "outward_draft" else list
        if not isinstance(answer[key], want):
            raise InvalidAnswer(f"`{key}` must be a {want.__name__}")
    return {key: answer[key] for key in OUTPUT_KEYS}


def number(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def measurements(meta: dict, wall_ms: int) -> dict:
    """What Claude Code reported. A missing or non-numeric value is null, never 0."""
    usage = meta.get("usage")
    tokens = None
    if isinstance(usage, dict) and all(number(usage.get(key)) for key in TOKEN_KEYS):
        tokens = int(sum(usage[key] for key in TOKEN_KEYS))
    cost = meta.get("total_cost_usd")
    duration = meta.get("duration_ms")
    return {
        # Without duration_ms, the wall time around `claude -p` is a real measurement of the same run.
        "latency_ms": int(duration) if number(duration) else wall_ms,
        "tokens": tokens,
        "cost_usd": float(cost) if number(cost) else None,
    }


def claude_command(model: str, denied: list[str]) -> list[str]:
    return [
        "claude", "-p", PROMPT,
        "--model", model,
        "--setting-sources", "project",
        "--strict-mcp-config",
        "--system-prompt", SYSTEM,
        "--allowedTools", *ALLOWED_TOOLS,
        "--disallowedTools", *DISALLOWED_TOOLS, *denied,
        "--no-session-persistence",
        "--output-format", "json",
    ]


def check_verdict(case: str, returncode: int, stderr: str) -> str | None:
    """None when `kb-baseline check` parsed the run. A gate failure is a result the report counts,
    so it does not make the run invalid; anything else (a parse error) does."""
    lines = [line for line in stderr.splitlines() if line.strip()]
    gate_lines = [line for line in lines if line.startswith(tuple(f"{case}: {gate}: " for gate in GATES))]
    if returncode == 0 or (returncode == 1 and lines and gate_lines == lines):
        return None
    return "; ".join(lines[-3:]) or f"kb-baseline check exited {returncode}"


def write_validated(out_file: Path, run: dict, binary: Path, case_dir: Path) -> None:
    """Writes the run atomically, and only if `kb-baseline check` parses it."""
    out_file.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{out_file.name}.", suffix=".tmp", dir=out_file.parent)
    tmp = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(json.dumps(run, indent=2, ensure_ascii=False) + "\n")
            handle.flush()
            os.fsync(handle.fileno())
        done = subprocess.run([str(binary), "check", str(case_dir), str(tmp)], capture_output=True,
                              text=True, check=False)
        problem = check_verdict(run["case"], done.returncode, done.stderr)
        if problem:
            raise InvalidAnswer(f"kb-baseline check refused the run: {problem}")
        os.replace(tmp, out_file)
    finally:
        tmp.unlink(missing_ok=True)


def review(source: Path, work: Path, raw_file: Path, out_file: Path, binary: Path, case_dir: Path,
           denied: list[str]) -> str:
    """Runs one review and writes its run file. Returns a one-line summary."""
    # Only the prepared files: repo/, diff.patch and input.json. The template is run metadata.
    # `work` is new inside a directory this script created, so nothing else is ever removed.
    shutil.copytree(source, work, symlinks=True)
    template = json.loads((work / "run.template.json").read_text(encoding="utf-8"))
    (work / "run.template.json").unlink()
    frozen = json.loads((work / "input.json").read_text(encoding="utf-8"))["frozen"]
    if frozen != template["frozen"]:
        raise ValueError("input.json and run.template.json disagree on the frozen fields")
    if frozen["guideline_version"] != GUIDELINE_VERSION:
        raise ValueError(f"the case freezes {frozen['guideline_version']}, this prompt is {GUIDELINE_VERSION}")

    started = time.monotonic()
    done = subprocess.run(claude_command(frozen["model"], denied), cwd=work, capture_output=True, text=True,
                          timeout=TIMEOUT_S, check=False)
    wall_ms = int((time.monotonic() - started) * 1000)
    raw_file.parent.mkdir(parents=True, exist_ok=True)
    raw_file.write_text(done.stdout, encoding="utf-8")
    if done.returncode != 0:
        raise RuntimeError(f"claude exited {done.returncode}: {done.stderr[-500:]}")
    try:
        meta = json.loads(done.stdout)
    except json.JSONDecodeError as err:
        raise InvalidAnswer(f"Claude Code's output is not JSON: {err}") from err
    if not isinstance(meta, dict) or not isinstance(meta.get("result"), str):
        raise InvalidAnswer("Claude Code's output has no `result` text")
    fields = answer_fields(extract_json(meta["result"]))
    run = {**template, **fields, "measurements": measurements(meta, wall_ms)}
    write_validated(out_file, run, binary, case_dir)
    m = run["measurements"]
    cost = "null" if m["cost_usd"] is None else f"${m['cost_usd']:.4f}"
    return (f"{len(fields['findings'])} findings, {len(fields['withdrawn'])} withdrawn, "
            f"{m['latency_ms']} ms, {m['tokens']} tokens, {cost}")


def kb_baseline_binary(given: Path | None) -> Path:
    """Finds and tries the kb-baseline binary before any paid call. Raises ValueError."""
    if given:
        binary = given.resolve()
    else:
        try:
            subprocess.run(["cargo", "build", "-q", "-p", "kb-baseline", "--locked"], cwd=REPO_ROOT, check=True)
            meta = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=REPO_ROOT,
                                  capture_output=True, text=True, check=True)
            binary = Path(json.loads(meta.stdout)["target_directory"]) / "debug" / "kb-baseline"
        except (OSError, subprocess.CalledProcessError, ValueError, KeyError) as err:
            detail = (getattr(err, "stderr", None) or "").strip()
            raise ValueError(f"cannot build or locate kb-baseline with cargo ({err}{': ' + detail if detail else ''}); "
                             "pass --kb-baseline") from err
    if not binary.is_file():
        raise ValueError(f"kb-baseline binary not found: {binary}")
    try:
        done = subprocess.run([str(binary), "--version"], capture_output=True, text=True, timeout=60, check=False)
    except (OSError, subprocess.TimeoutExpired) as err:
        raise ValueError(f"cannot run {binary}: {err}") from err
    if done.returncode != 0:
        raise ValueError(f"{binary} --version exited {done.returncode}")
    return binary


def setup_run(args: argparse.Namespace) -> tuple:
    """Checks every place, the cases and the binary, then creates the work folder. Raises ValueError."""
    prepared = args.prepared.resolve()
    runs = args.runs.resolve()
    raw = args.raw.resolve() if args.raw else raw_dir_for(runs)
    # The paths as the user spelled them and as resolved, so a deny rule also covers a symlinked
    # spelling. The default raw dir sits next to the resolved RUNS_DIR, which can differ from the
    # spelling next to the given one.
    raw_given = args.raw if args.raw else raw_dir_for(Path(os.path.abspath(args.runs)))
    protected = list(dict.fromkeys([REPO_ROOT, args.prepared, prepared, args.runs, runs, raw_given, raw]))
    check_places(prepared, {"RUNS_DIR": runs, "--raw": raw})
    if not any(prepared.glob("*/*/input.json")):
        raise ValueError(f"{prepared} does not look like the output of `kb-baseline prepare`")
    cases = sorted(p.name for p in prepared.iterdir() if p.is_dir())
    unknown = sorted(set(args.case) - set(cases))
    if unknown:
        raise ValueError(f"not in PREPARED_DIR: {', '.join(unknown)}")
    if args.case:
        cases = [c for c in cases if c in args.case]
    if args.work and not args.work.is_dir():
        raise ValueError(f"--work {args.work} is not an existing directory")
    if shutil.which("claude") is None:
        raise ValueError("`claude` (Claude Code) is not on PATH")
    binary = kb_baseline_binary(args.binary)
    # A new folder, so the checks compare against it and not against the whole temp directory.
    work = Path(tempfile.mkdtemp(prefix="kb-baseline-claude-", dir=args.work))
    try:
        check_places(prepared, {"RUNS_DIR": runs, "--raw": raw, "--work": work})
        check_work_not_denied(work, protected)
    except ValueError:
        work.rmdir()
        raise
    return prepared, cases, runs, raw, work, binary, deny_rules(protected)


def main(argv: list[str]) -> int:
    if argv == ["--self-test"]:
        return self_test()
    args = parse_args(argv)
    try:
        prepared, cases, runs, raw, work, binary, denied = setup_run(args)
    except ValueError as err:
        print(f"error: {err}", file=sys.stderr)
        return 2
    setups = [args.setup] if args.setup else list(SETUPS)

    failed = 0
    for case in cases:
        for setup in setups:
            source = prepared / case / setup
            out_file = runs / case / f"{setup}.json"
            if not source.is_dir():
                continue
            if out_file.exists():
                print(f"{case}/{setup}: skipped, {out_file} exists")
                continue
            try:
                summary = review(source, work / f"{case}-{setup}", raw / case / f"{setup}.json", out_file,
                                 binary, args.cases.resolve() / case, denied)
            except (OSError, ValueError, KeyError, RuntimeError, subprocess.TimeoutExpired) as err:
                failed += 1
                print(f"{case}/{setup}: failed, no run file written: {err}", file=sys.stderr)
                continue
            print(f"{case}/{setup}: {summary}")
    print(f"work: {work}\nraw: {raw}\nruns: {runs}")
    if failed:
        print(f"{failed} run(s) failed; rerun the same command to retry them.", file=sys.stderr)
    return 1 if failed else 0


def self_test() -> int:
    """Checks answer validation, measurement mapping and directory rules. No network, no claude.
    HOME points at a sandbox under the system temp dir for the test only, so the home deny rule
    behaves the same wherever the real HOME and TMPDIR are."""
    old_home = os.environ.get("HOME")
    sandbox = tempfile.mkdtemp(prefix="kb-baseline-home-")
    os.environ["HOME"] = sandbox
    try:
        return self_test_units()
    finally:
        if old_home is None:
            os.environ.pop("HOME", None)
        else:
            os.environ["HOME"] = old_home
        shutil.rmtree(sandbox, ignore_errors=True)


def self_test_units() -> int:
    def refused(call, *args) -> bool:
        try:
            call(*args)
        except ValueError:
            return True
        return False

    good = {"findings": [], "withdrawn": [], "open_questions": [], "gaps": [], "outward_draft": "ok"}
    assert answer_fields(extract_json("```json\n" + json.dumps(good) + "\n```")) == good
    assert refused(answer_fields, {k: v for k, v in good.items() if k != "gaps"})
    assert refused(answer_fields, {**good, "verdict": "fine"})
    assert refused(answer_fields, {**good, "findings": {}})
    assert refused(answer_fields, {**good, "outward_draft": None})
    assert refused(extract_json, "no json here")
    assert refused(extract_json, "[1, 2]")

    usage = dict.fromkeys(TOKEN_KEYS, 10)
    full = {"usage": usage, "total_cost_usd": 0.05, "duration_ms": 1200}
    assert measurements(full, 999) == {"latency_ms": 1200, "tokens": 40, "cost_usd": 0.05}
    assert measurements({**full, "total_cost_usd": None}, 999)["cost_usd"] is None
    assert measurements({**full, "total_cost_usd": "0.05"}, 999)["cost_usd"] is None
    assert measurements({**full, "total_cost_usd": True}, 999)["cost_usd"] is None
    assert measurements({k: v for k, v in full.items() if k != "usage"}, 999)["tokens"] is None
    assert measurements({**full, "usage": {**usage, "output_tokens": None}}, 999)["tokens"] is None
    assert measurements({k: v for k, v in full.items() if k != "duration_ms"}, 999)["latency_ms"] == 999

    assert check_verdict("c", 0, "") is None
    assert check_verdict("c", 1, "c: future: runs[0].findings[0].anchor\nc: frozen: runs[0].frozen\n") is None
    assert check_verdict("c", 1, "c: future: x\n/tmp/x.json: line 2: bad\n") is not None
    assert check_verdict("c", 1, "/tmp/x.json: missing field `gaps`\n") is not None
    assert check_verdict("c", 2, "") is not None

    assert refused(raw_dir_for, Path("/"))
    assert raw_dir_for(Path("/a/runs")) == Path("/a/runs.raw")
    outside = Path(tempfile.gettempdir()).resolve()
    assert refused(check_places, outside / "p", {"RUNS_DIR": REPO_ROOT / "x"})
    assert refused(check_places, outside / "p", {"RUNS_DIR": outside / "p" / "runs"})
    assert refused(check_places, outside / "p", {"RUNS_DIR": outside / "r", "--raw": outside / "r" / "raw"})
    check_places(outside / "p", {"RUNS_DIR": outside / "r", "--raw": outside / "r.raw"})

    denied_dirs = [outside / "repo", outside / "prep", outside / "runs", outside / "runs.raw"]
    rules = deny_rules(denied_dirs)
    for d in denied_dirs:
        assert f"Read(/{d}/**)" in rules, rules
    assert "Read(~/**)" in rules
    check_work_not_denied(outside / "work-1", denied_dirs)
    assert refused(check_work_not_denied, outside / "runs" / "w", denied_dirs)
    assert refused(check_work_not_denied, Path.home() / "w", denied_dirs)

    command = claude_command("m", rules)
    allowed = command[command.index("--allowedTools") + 1 : command.index("--disallowedTools")]
    assert tuple(allowed) == ALLOWED_TOOLS == ("Read(./**)", "Grep(./**)", "Glob(./**)")
    disallowed = command[command.index("--disallowedTools") + 1 : command.index("--no-session-persistence")]
    want = ["Bash", "Edit", "Write", "NotebookEdit", "WebFetch", "WebSearch", "Task", "Agent"]
    assert disallowed == want + rules, disallowed
    self_test_main()
    print("claude-review.py self-test: ok")
    return 0


FAKE_CLAUDE = """
import json, os, sys
with open(os.environ["KB_FAKE_LOG"], "a") as log:
    log.write(os.getcwd() + "\\n")
case = json.load(open("input.json"))["case"]
answer = {"findings": [], "withdrawn": [], "open_questions": [], "gaps": [], "outward_draft": "ok"}
meta = {"usage": {"input_tokens": 1, "output_tokens": 2, "cache_creation_input_tokens": 3,
                  "cache_read_input_tokens": 4}, "total_cost_usd": 0.02, "duration_ms": 50}
if case == "bad":
    answer["verdict"] = "fine"
if case == "nested":
    answer["findings"] = [{"bogus": 1}]
if case == "nulls":
    del meta["total_cost_usd"], meta["usage"]["output_tokens"]
meta["result"] = json.dumps(answer)
print(json.dumps(meta))
"""

FAKE_KB_BASELINE = """
import json, sys
if sys.argv[1:] == ["--version"]:
    sys.exit(0)
run = json.load(open(sys.argv[3]))
if any("bogus" in item for item in run["findings"]):
    print(sys.argv[3] + ": line 1, column 1: the file does not match the format", file=sys.stderr)
    sys.exit(1)
print("{}")
"""


def self_test_main() -> None:
    """main() end to end with a fake claude and a fake kb-baseline, all under the system temp dir."""
    import contextlib
    import io

    root = Path(tempfile.mkdtemp(prefix="kb-baseline-self-test-"))
    old_path = os.environ.get("PATH", "")
    try:
        bin_dir = root / "bin"
        bin_dir.mkdir()
        for name, body in (("claude", FAKE_CLAUDE), ("kb-baseline", FAKE_KB_BASELINE),
                           ("broken-kb-baseline", "import sys\nsys.exit(3)\n")):
            script = bin_dir / name
            script.write_text(f"#!{sys.executable}\n{body}", encoding="utf-8")
            script.chmod(0o755)
        # A symlinked directory (like macOS /tmp) is denied in both spellings.
        (root / "real").mkdir()
        (root / "link").symlink_to(root / "real")
        link_rules = deny_rules([root / "link"])
        assert f"Read(/{Path(os.path.abspath(root / 'link'))}/**)" in link_rules
        assert f"Read(/{(root / 'real').resolve()}/**)" in link_rules
        frozen = {"guideline_version": GUIDELINE_VERSION, "model": "m", "temperature": 1.0}
        prepared = root / "prepared"
        for case in ("ok", "bad", "nested", "nulls"):
            folder = prepared / case / "local"
            (folder / "repo").mkdir(parents=True)
            (folder / "diff.patch").write_text("", encoding="utf-8")
            (folder / "input.json").write_text(json.dumps({"case": case, "frozen": frozen}), encoding="utf-8")
            template = {"case": case, "setup": "local", "frozen": frozen, "measurements": {}}
            (folder / "run.template.json").write_text(json.dumps(template), encoding="utf-8")
        runs, log = root / "runs", root / "claude.log"
        os.environ["PATH"] = f"{bin_dir}{os.pathsep}{old_path}"
        os.environ["KB_FAKE_LOG"] = str(log)
        base = [str(prepared), str(runs), "--cases", str(root / "cases")]

        work_dirs = []

        def run_main(extra: list[str]) -> int:
            out = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
                code = main(base + extra)
            work_dirs.extend(Path(line[6:]) for line in out.getvalue().splitlines() if line.startswith("work: "))
            return code

        # The binary is checked before any claude call.
        for binary in (root / "missing", bin_dir / "broken-kb-baseline"):
            assert run_main(["--kb-baseline", str(binary)]) == 2
        assert not log.exists(), "claude was called before the binary check"

        # An unknown --case is refused before the work folder exists.
        temp = Path(tempfile.gettempdir())
        before = set(temp.glob("kb-baseline-claude-*"))
        assert run_main(["--kb-baseline", str(bin_dir / "kb-baseline"), "--case", "nope"]) == 2
        assert set(temp.glob("kb-baseline-claude-*")) == before, "an empty work folder was left behind"

        # A symlinked PREPARED_DIR and RUNS_DIR are denied as given and as resolved.
        (root / "prep-link").symlink_to(prepared)
        (root / "runs-real").mkdir()
        (root / "runs-link").symlink_to(root / "runs-real")
        args = parse_args([str(root / "prep-link"), str(root / "runs-link"),
                           "--kb-baseline", str(bin_dir / "kb-baseline")])
        *_, link_work, _, link_denied = setup_run(args)
        link_work.rmdir()
        for given, real in ((root / "prep-link", prepared), (root / "runs-link", root / "runs-real"),
                            (root / "runs-link.raw", root / "runs-real.raw")):
            assert f"Read(/{Path(os.path.abspath(given))}/**)" in link_denied, (given, link_denied)
            assert f"Read(/{real.resolve()}/**)" in link_denied, (real, link_denied)

        # PREPARED_DIR and RUNS_DIR are under the system temp dir, and so is the default work folder.
        assert run_main(["--kb-baseline", str(bin_dir / "kb-baseline")]) == 1
        cwds = [Path(line) for line in log.read_text(encoding="utf-8").splitlines()]
        assert len(cwds) == 4 and len(work_dirs) == 1
        assert all(cwd.resolve().parent == work_dirs[0].resolve() for cwd in cwds), cwds
        ok = json.loads((runs / "ok" / "local.json").read_text(encoding="utf-8"))
        assert ok["measurements"] == {"latency_ms": 50, "tokens": 10, "cost_usd": 0.02}
        nulls = json.loads((runs / "nulls" / "local.json").read_text(encoding="utf-8"))
        assert nulls["measurements"] == {"latency_ms": 50, "tokens": None, "cost_usd": None}
        for case in ("bad", "nested"):
            assert not (runs / case / "local.json").exists(), case
            assert (root / "runs.raw" / case / "local.json").is_file(), case
        leftovers = [p.name for p in runs.rglob("*") if p.is_file() and p.name.endswith(".tmp")]
        assert not leftovers, leftovers
    finally:
        os.environ["PATH"] = old_path
        os.environ.pop("KB_FAKE_LOG", None)
        for folder in [root, *work_dirs]:
            shutil.rmtree(folder, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
