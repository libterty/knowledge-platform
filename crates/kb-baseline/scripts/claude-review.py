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
ALLOWED_TOOLS = ("Read(./**)", "Grep(./**)", "Glob(./**)")
DISALLOWED_TOOLS = "Bash Edit Write NotebookEdit WebFetch WebSearch Task Agent"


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


def claude_command(model: str) -> list[str]:
    return [
        "claude", "-p", PROMPT,
        "--model", model,
        "--setting-sources", "project",
        "--strict-mcp-config",
        "--system-prompt", SYSTEM,
        "--allowedTools", *ALLOWED_TOOLS,
        "--disallowedTools", DISALLOWED_TOOLS,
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


def review(source: Path, work: Path, raw_file: Path, out_file: Path, binary: Path, case_dir: Path) -> str:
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
    done = subprocess.run(claude_command(frozen["model"]), cwd=work, capture_output=True, text=True,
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
    if given:
        return given.resolve()
    subprocess.run(["cargo", "build", "-q", "-p", "kb-baseline", "--locked"], cwd=REPO_ROOT, check=True)
    target = Path(os.environ.get("CARGO_TARGET_DIR") or "target")
    return (REPO_ROOT / target / "debug" / "kb-baseline").resolve()


def main(argv: list[str]) -> int:
    if argv == ["--self-test"]:
        return self_test()
    args = parse_args(argv)
    prepared = args.prepared.resolve()
    runs = args.runs.resolve()
    try:
        raw = (args.raw.resolve() if args.raw else raw_dir_for(runs))
        work_base = (args.work or Path(tempfile.gettempdir())).resolve()
        if not work_base.is_dir():
            raise ValueError(f"--work {work_base} is not an existing directory")
        check_places(prepared, {"RUNS_DIR": runs, "--raw": raw, "--work": work_base})
        if not any(prepared.glob("*/*/input.json")):
            raise ValueError(f"{prepared} does not look like the output of `kb-baseline prepare`")
    except ValueError as err:
        print(f"error: {err}", file=sys.stderr)
        return 2
    if shutil.which("claude") is None:
        print("error: `claude` (Claude Code) is not on PATH", file=sys.stderr)
        return 2

    cases = sorted(p.name for p in prepared.iterdir() if p.is_dir())
    if args.case:
        unknown = sorted(set(args.case) - set(cases))
        if unknown:
            print(f"error: not in PREPARED_DIR: {', '.join(unknown)}", file=sys.stderr)
            return 2
        cases = [c for c in cases if c in args.case]
    setups = [args.setup] if args.setup else list(SETUPS)
    binary = kb_baseline_binary(args.binary)
    work = Path(tempfile.mkdtemp(prefix="kb-baseline-claude-", dir=work_base))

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
                                 binary, args.cases.resolve() / case)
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
    """Checks answer validation, measurement mapping and directory rules. No network, no claude."""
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

    command = claude_command("m")
    allowed = command[command.index("--allowedTools") + 1 : command.index("--disallowedTools")]
    assert allowed == ["Read(./**)", "Grep(./**)", "Glob(./**)"]
    assert {"Agent", "Task", "Bash"} <= set(command[command.index("--disallowedTools") + 1].split())
    print("claude-review.py self-test: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
