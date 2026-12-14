"""Check incremental builds of both manual consumers in a disposable workspace.

Run with pnpm exec python3 scripts/check-manual-rebuild.py on macOS.
"""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]


def check(work, step, *extra_checks):
    print(f"Checking {step}", flush=True)
    env = dict(os.environ, CARGO_TARGET_DIR=str(work / "target"),
               CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_DEV_STRIP="none",
               CARGO_NET_OFFLINE="true")

    def run(*args):
        subprocess.run(args, cwd=work, env=env, check=True)

    run("cargo", "test", "--locked", "-p", "factory-app", "--test", "documentation_flows",
        "installed_manual_opens_each_public_page_and_every_repeated_heading")
    run("cargo", "build", "--locked", "-p", "factory-mcp", "--example", "help")
    run(sys.executable, "scripts/check-mcp.py", "target/debug/examples/help", "0.0.0",
        "Protocol.test_resources", "Protocol.test_installed_manual", *extra_checks)


def exercise(work):
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "deny.toml", "nsh.json"):
        shutil.copy2(ROOT / name, work / name)
    for name in (".cargo", "assets", "crates", "man", "scripts"):
        shutil.copytree(ROOT / name, work / name)
    for name in (".pnpm", "node_modules"):
        (work / name).symlink_to(ROOT / name, target_is_directory=True)

    examples = ("Protocol.test_list_examples", "Protocol.test_get_example", "Protocol.test_search")
    check(work, "original", *examples)

    charts = work / "man/workflows/statecharts.md"
    source = charts.read_text()
    charts.write_text(source.replace("id: greeting\n", "id: greeting\ndescription: Try retry-check next.\n", 1))
    check(work, "earlier example match", *examples, "Protocol.fixture_earlier_example")
    charts.write_text(source)

    about = work / "man/about/README.md"
    original = about.read_text()
    about.write_text(original + "\n## Offline fixture\n\nChanged in place.\n")
    check(work, "edit")

    topic = about.with_name("fixture.md")
    topic.write_text("# Fixture\n\n## Repeat\n\nFirst.\n\n## Repeat {#repeat-1}\n\nSecond.\n")
    about.write_text(original + f"\n[Fixture]({topic.name})\n")
    check(work, "addition")
    topic = topic.rename(about.with_name("renamed.md"))
    about.write_text(original + f"\n[Fixture]({topic.name})\n")
    check(work, "rename")
    topic.unlink()
    about.write_text(original)
    check(work, "removal")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="bruk-manual-") as tmp:
        exercise(Path(tmp))
