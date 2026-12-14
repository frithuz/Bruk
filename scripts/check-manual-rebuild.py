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


def build_env(work):
    return dict(os.environ, CARGO_TARGET_DIR=str(work / "target"),
                CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_DEV_STRIP="none",
                CARGO_NET_OFFLINE="true")


def check(work, step, *extra_checks, flows=()):
    print(f"Checking {step}", flush=True)
    env = build_env(work)

    def run(*args):
        subprocess.run(args, cwd=work, env=env, check=True)

    run("cargo", "test", "--locked", "-p", "factory-manual", "--lib", "tests::catalog")
    run("cargo", "build", "--locked", "-p", "factory-mcp", "--example", "help")
    run(sys.executable, "scripts/check-mcp.py", "target/debug/examples/help", "0.0.0",
        "Protocol.test_resources", "Protocol.test_installed_manual", *extra_checks)
    run("cargo", "test", "--locked", "-p", "factory-app", "--test", "documentation_flows", "--",
        "--exact", "installed_manual_opens_each_public_page_and_every_repeated_heading", *flows)


def check_collision(work):
    print("Checking duplicate approval heading", flush=True)
    result = subprocess.run(("cargo", "build", "--locked", "-p", "factory-manual"),
                            cwd=work, env=build_env(work), capture_output=True, text=True)
    expected = ("workflows/statecharts.md", "duplicate heading ID #approval-and-waiting-cycles",
                '"Approval and waiting cycles!"', '"Approval and waiting cycles"', "{#distinct-id}")
    if result.returncode == 0 or not all(part in result.stderr for part in expected):
        raise AssertionError(f"Expected a heading collision with {expected}, got {result.stderr}")


def exercise(work):
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "deny.toml", "nsh.json",
                 "build-channel", "channels.json"):
        shutil.copy2(ROOT / name, work / name)
    for name in (".cargo", "assets", "crates", "man", "scripts"):
        shutil.copytree(ROOT / name, work / name)
    for name in (".pnpm", "node_modules"):
        (work / name).symlink_to(ROOT / name, target_is_directory=True)

    examples = ("Protocol.test_list_examples", "Protocol.test_get_example", "Protocol.test_search")
    navigation = ("contents_are_one_tab_stop_and_arrows_select_and_disclose_nested_pages",
                  "contents_reach_every_page_once_and_indexes_open_separately",
                  "outline_jumps_and_the_sidebar_fits_at_minimum_size")
    search = "search_keeps_the_shared_order_and_query_across_visits"
    check(work, "original", *examples, flows=(*navigation, search))

    charts = work / "man/workflows/statecharts.md"
    source = charts.read_text()
    charts.write_text(source.replace("id: greeting\n", "id: greeting\ndescription: Try retry-check next.\n", 1))
    check(work, "earlier example match", *examples, "Protocol.fixture_earlier_example")
    charts.write_text(source)

    index = work / "man/README.md"
    contents = index.read_text()
    rows = contents.splitlines(keepends=True)
    agents = next(row for row in rows if "](agents/README.md)" in row)
    rows.remove(agents)
    projects = next(i for i, row in enumerate(rows) if "](projects/README.md)" in row)
    rows.insert(projects, agents)
    index.write_text("".join(rows))
    approval = "## Approval and waiting cycles\n"
    charts.write_text(source.replace(approval, "## Outline fixture\n\nAn extra section.\n\n" + approval, 1))
    check(work, "reordered topics and inserted heading", "Protocol.fixture_editorial_order",
          "Protocol.test_read_docs", flows=navigation)
    index.write_text(contents)
    charts.write_text(source)

    project_page = work / "man/projects/README.md"
    projects_source = project_page.read_text()
    project_page.write_text(projects_source + "\n## Retry Step on a failed run\n\nHow do I retry a failed check?\n")
    check(work, "same heading on two pages", "Protocol.fixture_earlier_page", flows=(search,))
    project_page.write_text(projects_source)

    charts.write_text(source.replace(approval, "## Approval and waiting cycles!\n\nIntroduction.\n\n" + approval, 1))
    check_collision(work)
    charts.write_text(source)

    about = work / "man/about/README.md"
    original = about.read_text()
    about.write_text(original + "\n## Offline fixture\n\nChanged in place.\n")
    check(work, "edit")

    topic = about.with_name("fixture.md")
    topic.write_text("# Fixture\n\n## Repeat\n\nFirst.\n\n## Repeat {#other-repeat}\n\nSecond.\n")
    about.write_text(original + f"\n[Fixture]({topic.name})\n")
    check(work, "addition", "Protocol.fixture_repeated_headings")
    topic = topic.rename(about.with_name("renamed.md"))
    about.write_text(original + f"\n[Fixture]({topic.name})\n")
    check(work, "rename")
    topic.unlink()
    about.write_text(original)
    check(work, "removal and restored manual", "Protocol.test_read_docs", flows=(*navigation, search))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="bruk-manual-") as tmp:
        exercise(Path(tmp))
