"""Pytest fixtures and isolated virtual environment helpers for wheel verification."""

from __future__ import annotations

import dataclasses
import datetime
import inspect
import os
import pathlib
import shutil
import subprocess
import sys
import zipfile
from collections.abc import Mapping, Sequence

import pytest

TIMEOUT = datetime.timedelta(minutes=2)
SDIST_BUILD_TIMEOUT = datetime.timedelta(minutes=10)

CLEAN_PYTHON = (
    inspect.cleandoc(
        """
        def compute_total() -> int:
            return 0
        """
    )
    + "\n"
)
VIOLATING_PYTHON = (
    inspect.cleandoc(
        """
        def compute_total(q: int) -> int:
            return q
        """
    )
    + "\n"
)
VIOLATING_RUST = (
    inspect.cleandoc(
        """
        pub fn compute_total(q: u64) -> u64 {
            q
        }
        """
    )
    + "\n"
)
FIXTURE_FILES = (
    ("clean.py", CLEAN_PYTHON),
    ("violating.py", VIOLATING_PYTHON),
    ("violating.rs", VIOLATING_RUST),
)


@dataclasses.dataclass(frozen=True, slots=True)
class Outcome:
    """Exit status and captured streams of one process."""

    exit_code: int
    stdout: str
    stderr: str


@dataclasses.dataclass(frozen=True, slots=True)
class SuiteConfig:
    """Resolved CLI configuration shared across the verification session."""

    wheel: pathlib.Path | None
    sdist: pathlib.Path | None
    interpreters: tuple[str, ...]
    reference_binary: pathlib.Path | None


@dataclasses.dataclass(frozen=True, slots=True)
class WheelArchive:
    """Extracted entry inventory and WHEEL metadata of the built wheel archive."""

    entries: frozenset[str]
    script_entries: tuple[str, ...]
    wheel_metadata: str


@dataclasses.dataclass(frozen=True, slots=True)
class NativeRunner:
    """Isolated runner bound to the standalone native `omnicoach` reference binary."""

    binary: pathlib.Path
    root: pathlib.Path
    env: Mapping[str, str]

    def run(
        self, args: Sequence[str], *, cwd: pathlib.Path | None = None
    ) -> Outcome:
        """Run the standalone reference binary with `args`.

        Args:
            args: Command-line arguments forwarded to the standalone binary.
            cwd: Working directory for execution; defaults to `self.root` when `None`.
        """
        return _run_command(
            [str(self.binary), *args],
            cwd=cwd or self.root,
            env=self.env,
        )


@dataclasses.dataclass(frozen=True, slots=True)
class Venv:
    """A fresh virtual environment isolated from user Python and omnicoach config."""

    root: pathlib.Path
    env: Mapping[str, str]

    @classmethod
    def create(cls, root: pathlib.Path, interpreter: str) -> Venv:
        """Create an isolated virtual environment under `root` with a `.git` boundary."""
        env = _prepare_isolated_root(root)
        _check_command(
            ["uv", "venv", "--python", interpreter, str(root / "venv")],
            cwd=root,
            env=env,
        )
        return cls(root=root, env=env)

    def executable(self, stem: str) -> pathlib.Path:
        """Return the path of console script or interpreter `stem` inside the environment."""
        return self.root / "venv" / "bin" / stem

    def install(
        self, artifact: pathlib.Path, extra_env: Mapping[str, str] | None = None
    ) -> None:
        """Install a wheel or sdist into the environment with `uv pip`.

        Args:
            artifact: Wheel or sdist archive to install.
            extra_env: Additional environment variables merged onto `self.env`; `None` adds none.
        """
        _check_command(
            [
                "uv",
                "pip",
                "install",
                "--python",
                str(self.executable("python")),
                str(artifact),
            ],
            cwd=self.root,
            env={**self.env, **(extra_env or {})},
            timeout=SDIST_BUILD_TIMEOUT,
        )

    def run(
        self,
        command: Sequence[str],
        *,
        cwd: pathlib.Path | None = None,
        stdin: str | None = None,
    ) -> Outcome:
        """Run `command` inside the virtual environment and capture its output.

        Args:
            command: Executable and arguments to run.
            cwd: Working directory for execution; defaults to `self.root` when `None`.
            stdin: UTF-8 text fed to standard input; `None` connects `/dev/null`.
        """
        return _run_command(command, cwd=cwd or self.root, env=self.env, stdin=stdin)

    def run_closed_stdout(
        self,
        command: Sequence[str],
        *,
        cwd: pathlib.Path | None = None,
        stdin: str | None = None,
    ) -> Outcome:
        """Run `command` with stdout connected to an already-closed pipe read end.

        Args:
            command: Executable and arguments to run.
            cwd: Working directory for execution; defaults to `self.root` when `None`.
            stdin: UTF-8 text fed to standard input; `None` connects `/dev/null`.
        """
        return _run_with_closed_stdout(
            command, cwd=cwd or self.root, env=self.env, stdin=stdin
        )

    def check(self, command: Sequence[str]) -> None:
        """Run `command` inside the environment and fail loudly on non-zero exit."""
        _check_command(command, cwd=self.root, env=self.env)


def pytest_addoption(parser: pytest.Parser) -> None:
    """Register wheel, sdist, reference binary, and Python interpreter CLI flags."""
    group = parser.getgroup("omnicoach wheel verification")
    group.addoption(
        "--wheel-dir",
        type=pathlib.Path,
        default=None,
        help="Optional directory containing the single built .whl artifact to verify.",
    )
    group.addoption(
        "--sdist-dir",
        type=pathlib.Path,
        default=None,
        help="Optional directory containing the single built .tar.gz source distribution.",
    )
    group.addoption(
        "--python",
        action="append",
        dest="python_interpreters",
        default=[],
        help="Interpreter passed to `uv venv --python` (repeatable; default: current Python).",
    )
    group.addoption(
        "--reference-binary",
        default=None,
        help="Standalone omnicoach binary for output parity.",
    )


def pytest_generate_tests(metafunc: pytest.Metafunc) -> None:
    """Parametrize every interpreter-backed fixture over `--python` entries."""
    if "interpreter" in metafunc.fixturenames:
        interpreters = _resolve_interpreters(metafunc.config)
        metafunc.parametrize("interpreter", interpreters, scope="session")


@pytest.fixture(scope="session")
def suite_config(request: pytest.FixtureRequest) -> SuiteConfig:
    """Return resolved wheel, sdist, interpreter, and reference binary paths."""
    wheel_dir: pathlib.Path | None = request.config.getoption("--wheel-dir")
    sdist_dir: pathlib.Path | None = request.config.getoption("--sdist-dir")
    if wheel_dir is None and sdist_dir is None:
        raise pytest.UsageError("at least one of --wheel-dir or --sdist-dir is required")
    try:
        wheel = _single_match(wheel_dir, "*.whl") if wheel_dir is not None else None
        sdist = _single_match(sdist_dir, "*.tar.gz") if sdist_dir is not None else None
    except ValueError as error:
        raise pytest.UsageError(str(error)) from error

    interpreters = _resolve_interpreters(request.config)

    reference_binary: pathlib.Path | None = None
    raw_reference: str | None = request.config.getoption("--reference-binary")
    if raw_reference is not None:
        resolved = shutil.which(raw_reference)
        if resolved is None:
            raise pytest.UsageError(f"reference binary not found: {raw_reference}")
        reference_binary = pathlib.Path(resolved).resolve()

    return SuiteConfig(
        wheel=wheel,
        sdist=sdist,
        interpreters=interpreters,
        reference_binary=reference_binary,
    )


@pytest.fixture(scope="session")
def fixtures_dir(tmp_path_factory: pytest.TempPathFactory) -> pathlib.Path:
    """Provide a read-only fixture directory with a `.git` config boundary."""
    root = tmp_path_factory.mktemp("omnicoach-fixtures")
    (root / ".git").mkdir()
    for name, content in FIXTURE_FILES:
        (root / name).write_text(content, encoding="utf-8")
    return root


@pytest.fixture(scope="session")
def wheel_artifact(suite_config: SuiteConfig) -> pathlib.Path:
    """Return the built wheel archive or skip wheel checks when absent."""
    if suite_config.wheel is None:
        pytest.skip("no --wheel-dir provided")
    return suite_config.wheel


@pytest.fixture(scope="session")
def wheel_archive(wheel_artifact: pathlib.Path) -> WheelArchive:
    """Return the built wheel archive's normalized entry inventory and WHEEL metadata."""
    with zipfile.ZipFile(wheel_artifact) as archive:
        entries = frozenset(archive.namelist())
        wheel_files = [entry for entry in entries if entry.endswith(".dist-info/WHEEL")]
        wheel_metadata = (
            archive.read(wheel_files[0]).decode("utf-8") if len(wheel_files) == 1 else ""
        )
    scripts = tuple(sorted(entry for entry in entries if ".data/scripts/" in entry))
    return WheelArchive(
        entries=entries,
        script_entries=scripts,
        wheel_metadata=wheel_metadata,
    )


@pytest.fixture(scope="session")
def reference_binary(suite_config: SuiteConfig) -> pathlib.Path:
    """Return the standalone reference binary or skip parity checks when absent."""
    if suite_config.reference_binary is None:
        pytest.skip("no --reference-binary provided")
    return suite_config.reference_binary


@pytest.fixture(scope="session")
def native_runner(
    reference_binary: pathlib.Path,
    tmp_path_factory: pytest.TempPathFactory,
) -> NativeRunner:
    """Provide an isolated runner for the standalone native reference binary."""
    root = tmp_path_factory.mktemp("omnicoach-native")
    env = _prepare_isolated_root(root)
    return NativeRunner(binary=reference_binary, root=root, env=env)


@pytest.fixture(scope="session")
def sdist_artifact(suite_config: SuiteConfig) -> pathlib.Path:
    """Return the source distribution archive or skip sdist checks when absent."""
    if suite_config.sdist is None:
        pytest.skip("no --sdist-dir provided")
    return suite_config.sdist


@pytest.fixture(scope="session")
def installed_venv(
    interpreter: str,
    wheel_artifact: pathlib.Path,
    tmp_path_factory: pytest.TempPathFactory,
) -> Venv:
    """Create an isolated venv for `interpreter` and install the built wheel once."""
    root = tmp_path_factory.mktemp("omnicoach-wheel")
    venv = Venv.create(root, interpreter)
    venv.install(wheel_artifact)
    return venv


@pytest.fixture(scope="session")
def sdist_venv(
    suite_config: SuiteConfig,
    sdist_artifact: pathlib.Path,
    tmp_path_factory: pytest.TempPathFactory,
) -> Venv:
    """Build and install the source distribution with `--locked` in an isolated venv."""
    root = tmp_path_factory.mktemp("omnicoach-sdist")
    venv = Venv.create(root, suite_config.interpreters[0])
    venv.install(sdist_artifact, extra_env={"MATURIN_PEP517_ARGS": "--locked"})
    return venv


def _resolve_interpreters(config: pytest.Config) -> tuple[str, ...]:
    """Return deduplicated interpreter specs from `--python` or the active executable."""
    raw_pythons = config.getoption("python_interpreters") or [sys.executable]
    return tuple(dict.fromkeys(raw_pythons))


def _prepare_isolated_root(root: pathlib.Path) -> dict[str, str]:
    """Create `.git` and `xdg` markers in `root` and return a scrubbed environment."""
    (root / ".git").mkdir()
    xdg_dir = root / "xdg"
    xdg_dir.mkdir()
    env = {
        key: value
        for key, value in os.environ.items()
        if key not in {"PYTHONPATH", "PYTHONHOME", "VIRTUAL_ENV"}
    }
    env |= {"XDG_CONFIG_HOME": str(xdg_dir), "NO_COLOR": "1"}
    return env


def _single_match(directory: pathlib.Path, pattern: str) -> pathlib.Path:
    """Return the only file matching `pattern` in `directory`."""
    matches = sorted(directory.glob(pattern))
    if len(matches) != 1:
        raise ValueError(
            f"Expected exactly one {pattern} in {directory}, found {matches}"
        )
    return matches[0].resolve()


def _run_command(
    command: Sequence[str],
    *,
    cwd: pathlib.Path,
    env: Mapping[str, str],
    stdin: str | None = None,
) -> Outcome:
    """Run `command` to completion and capture its streams as text.

    Args:
        command: Executable and arguments to run.
        cwd: Working directory for the subprocess.
        env: Process environment mapping.
        stdin: UTF-8 text fed to standard input; `None` connects `/dev/null`.
    """
    completed = subprocess.run(
        command,
        cwd=cwd,
        env=env,
        input=stdin,
        stdin=None if stdin is not None else subprocess.DEVNULL,
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=TIMEOUT.total_seconds(),
        check=False,
    )
    return Outcome(completed.returncode, completed.stdout, completed.stderr)


def _run_with_closed_stdout(
    command: Sequence[str],
    *,
    cwd: pathlib.Path,
    env: Mapping[str, str],
    stdin: str | None = None,
) -> Outcome:
    """Run `command` with stdout connected to an already-closed pipe read end.

    Args:
        command: Executable and arguments to run.
        cwd: Working directory for the subprocess.
        env: Process environment mapping.
        stdin: UTF-8 text fed to standard input; `None` connects `/dev/null`.
    """
    read_fd, write_fd = os.pipe()
    os.close(read_fd)
    try:
        completed = subprocess.run(
            command,
            cwd=cwd,
            env=env,
            input=stdin,
            stdin=None if stdin is not None else subprocess.DEVNULL,
            stdout=write_fd,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            timeout=TIMEOUT.total_seconds(),
            check=False,
        )
    finally:
        os.close(write_fd)
    return Outcome(completed.returncode, "", completed.stderr)


def _check_command(
    command: Sequence[str],
    *,
    cwd: pathlib.Path,
    env: Mapping[str, str],
    timeout: datetime.timedelta = TIMEOUT,
) -> None:
    """Run a setup command, raising with its output if it exits non-zero."""
    completed = subprocess.run(
        command,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=timeout.total_seconds(),
        check=False,
    )
    if completed.returncode != 0:
        output = f"{completed.stdout}\n{completed.stderr}"
        raise RuntimeError(f"Expected {command} to succeed, got: {output}")
