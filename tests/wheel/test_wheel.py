"""Verify built omnicoach cp310-abi3 wheels and optional source distributions."""

from __future__ import annotations

import dataclasses
import inspect
import json
import pathlib
import sys
from collections.abc import Sequence
from typing import TYPE_CHECKING

import pytest

if TYPE_CHECKING:
    from .conftest import NativeRunner, Outcome, Venv, WheelArchive

MAX_WHEEL_BYTES = 15 * 1024 * 1024
RULE = "single-letter-name"
SAFE_COMMAND = "cargo test"
VIOLATING_PYTHON = (
    inspect.cleandoc(
        """
        def compute_total(q: int) -> int:
            return q
        """
    )
    + "\n"
)
EXTENSION_ENTRY = "omnicoach/_omnicoach.abi3.so"
REQUIRED_ENTRIES = frozenset(
    {
        "omnicoach/__init__.py",
        "omnicoach/__main__.py",
        "omnicoach/_cli.py",
        "omnicoach/_omnicoach.pyi",
        "omnicoach/py.typed",
    }
)


@dataclasses.dataclass(frozen=True, slots=True)
class CliCase:
    """One CLI invocation (run from the fixtures directory) and its expected result."""

    args: Sequence[str]
    exit_code: int
    stdout_contains: str = ""


CLI_CASES = (
    CliCase(("--version",), 0, "omnicoach "),
    CliCase(("--help",), 0, "Usage: omnicoach"),
    CliCase(("--list-rules",), 0, RULE),
    CliCase(("--list-tags",), 0),
    CliCase(("--explain", RULE), 0, RULE),
    CliCase(("code", "--select", RULE, "clean.py"), 0),
    CliCase(("code", "--select", RULE, "violating.py"), 1, RULE),
    CliCase(("code", "--select", RULE, "violating.rs"), 1, RULE),
    CliCase(("code", "--format", "json", "--select", RULE, "violating.py"), 1, RULE),
    CliCase(("code", "missing.py"), 2),
    CliCase(("command", "--cmd", SAFE_COMMAND), 0),
    CliCase(("graph", "clean.py", "--depth", "module"), 0),
)
MODULE_PARITY_FLAGS = ("--version", "--help")
CLOSED_PIPE_CASES = (
    CliCase(("--help",), 0),
    CliCase(("--list-rules",), 0),
    CliCase(("code", "--format", "json", "--select", RULE, "violating.py"), 1),
)


@pytest.fixture(scope="session")
def wheel_cli_outcomes(
    installed_venv: Venv, fixtures_dir: pathlib.Path
) -> dict[tuple[str, ...], Outcome]:
    """Run each `CLI_CASES` invocation once per installed-wheel session."""
    executable = str(installed_venv.executable("omnicoach"))
    return {
        tuple(case.args): installed_venv.run([executable, *case.args], cwd=fixtures_dir)
        for case in CLI_CASES
    }


@pytest.fixture(scope="session")
def native_cli_outcomes(
    native_runner: NativeRunner, fixtures_dir: pathlib.Path
) -> dict[tuple[str, ...], Outcome]:
    """Run each `CLI_CASES` invocation once for the standalone reference binary."""
    return {
        tuple(case.args): native_runner.run(case.args, cwd=fixtures_dir)
        for case in CLI_CASES
    }


def test_wheel_archive_tag_and_size(wheel_artifact: pathlib.Path) -> None:
    """Verify the built wheel uses the `cp310-abi3` tag and fits within the size ceiling."""
    assert "-cp310-abi3-" in wheel_artifact.name
    assert wheel_artifact.stat().st_size <= MAX_WHEEL_BYTES


def test_wheel_archive_entries_and_no_scripts(wheel_archive: WheelArchive) -> None:
    """Verify required package files are present and no script stubs are packaged."""
    assert REQUIRED_ENTRIES <= wheel_archive.entries
    assert wheel_archive.script_entries == ()


def test_wheel_abi3_tag_and_single_extension(wheel_archive: WheelArchive) -> None:
    """Verify `.dist-info/WHEEL` declares `cp310-abi3` and packs one native extension."""
    assert EXTENSION_ENTRY in wheel_archive.entries
    assert sum(name.endswith(".so") for name in wheel_archive.entries) == 1
    assert "Tag: cp310-abi3-" in wheel_archive.wheel_metadata


def test_native_extension_exports_run_cli(installed_venv: Venv) -> None:
    """Verify the compiled extension imports cleanly and exposes callable `run_cli`."""
    outcome = installed_venv.run(
        [
            str(installed_venv.executable("python")),
            "-c",
            "from omnicoach._omnicoach import run_cli; assert callable(run_cli)",
        ]
    )
    assert outcome.exit_code == 0, outcome.stderr


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS Mach-O signature check")
def test_macos_extension_codesign(installed_venv: Venv) -> None:
    """Verify the installed `_omnicoach.abi3.so` retains a valid Mach-O code signature."""
    locate = installed_venv.run(
        [
            str(installed_venv.executable("python")),
            "-c",
            "import omnicoach._omnicoach as m; print(m.__file__)",
        ]
    )
    assert locate.exit_code == 0, locate.stderr
    installed_venv.check(["codesign", "--verify", "--strict", locate.stdout.rstrip("\n")])


@pytest.mark.parametrize("case", CLI_CASES, ids=lambda case: "_".join(case.args))
def test_cli_subcommands(
    wheel_cli_outcomes: dict[tuple[str, ...], Outcome],
    case: CliCase,
) -> None:
    """Verify wheel console entrypoint exit codes and stream snippets across subcommands."""
    outcome = wheel_cli_outcomes[tuple(case.args)]
    assert outcome.exit_code == case.exit_code, outcome.stderr
    assert case.stdout_contains in outcome.stdout


@pytest.mark.parametrize("case", CLI_CASES, ids=lambda case: "_".join(case.args))
def test_native_binary_parity(
    native_cli_outcomes: dict[tuple[str, ...], Outcome],
    wheel_cli_outcomes: dict[tuple[str, ...], Outcome],
    case: CliCase,
) -> None:
    """Verify exact exit-code, stdout, and stderr parity against the standalone binary."""
    assert wheel_cli_outcomes[tuple(case.args)] == native_cli_outcomes[tuple(case.args)]


@pytest.mark.parametrize("cli_flag", MODULE_PARITY_FLAGS)
def test_python_module_entrypoint_parity(
    installed_venv: Venv,
    fixtures_dir: pathlib.Path,
    wheel_cli_outcomes: dict[tuple[str, ...], Outcome],
    cli_flag: str,
) -> None:
    """Verify `python -m omnicoach` matches the installed `omnicoach` console script."""
    via_module = installed_venv.run(
        [str(installed_venv.executable("python")), "-m", "omnicoach", cli_flag],
        cwd=fixtures_dir,
    )
    assert via_module == wheel_cli_outcomes[(cli_flag,)]


def test_antigravity_pre_tool_use_allows_safe_command(
    installed_venv: Venv, tmp_path: pathlib.Path
) -> None:
    """Verify a clean command passes `hook antigravity pre-tool-use` silently."""
    (tmp_path / ".git").mkdir()
    payload = {
        "workspacePaths": [str(tmp_path)],
        "toolCall": {
            "name": "run_command",
            "args": {"CommandLine": SAFE_COMMAND, "Cwd": str(tmp_path)},
        },
    }
    outcome = installed_venv.run(
        [str(installed_venv.executable("omnicoach")), "hook", "antigravity", "pre-tool-use"],
        cwd=tmp_path,
        stdin=json.dumps(payload),
    )
    assert outcome.exit_code == 0, outcome.stderr
    assert outcome.stdout == ""
    assert outcome.stderr == ""


def test_antigravity_hook_injects_violating_edit(
    installed_venv: Venv, tmp_path: pathlib.Path
) -> None:
    """Verify a violating edit queued on `pre-tool-use` is injected on `pre-invocation`."""
    (tmp_path / ".git").mkdir()
    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    hook = [str(installed_venv.executable("omnicoach")), "hook", "antigravity"]
    edit_payload = {
        "workspacePaths": [str(tmp_path)],
        "artifactDirectoryPath": str(artifacts),
        "toolCall": {
            "name": "write_to_file",
            "args": {
                "TargetFile": str(tmp_path / "proposed.py"),
                "CodeContent": VIOLATING_PYTHON,
            },
        },
    }
    edit = installed_venv.run(
        [*hook, "pre-tool-use"], cwd=tmp_path, stdin=json.dumps(edit_payload)
    )
    injection = installed_venv.run(
        [*hook, "pre-invocation"],
        cwd=tmp_path,
        stdin=json.dumps({"artifactDirectoryPath": str(artifacts)}),
    )
    assert edit.exit_code == 0, edit.stderr
    assert edit.stderr == ""
    assert injection.exit_code == 0, injection.stderr
    assert RULE in json.dumps(json.loads(injection.stdout))


@pytest.mark.parametrize("case", CLOSED_PIPE_CASES, ids=lambda case: "_".join(case.args))
def test_cli_closed_stdout_epipe(
    installed_venv: Venv, fixtures_dir: pathlib.Path, case: CliCase
) -> None:
    """Verify CLI invocations exit cleanly without stderr noise on closed stdout pipes."""
    outcome = installed_venv.run_closed_stdout(
        [str(installed_venv.executable("omnicoach")), *case.args],
        cwd=fixtures_dir,
    )
    assert outcome.exit_code == case.exit_code
    assert outcome.stdout == ""
    assert outcome.stderr == ""


def test_sdist_locked_build_and_lints_rust(
    sdist_venv: Venv, fixtures_dir: pathlib.Path
) -> None:
    """Verify the source distribution builds cleanly with `--locked` and lints Rust."""
    outcome = sdist_venv.run(
        [
            str(sdist_venv.executable("omnicoach")),
            "code",
            "--select",
            RULE,
            "violating.rs",
        ],
        cwd=fixtures_dir,
    )
    assert outcome.exit_code == 1, outcome.stderr
    assert RULE in outcome.stdout
