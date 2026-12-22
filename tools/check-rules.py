import re
import subprocess
import tempfile
import textwrap
from pathlib import Path


def run(args, **kwargs):
    return subprocess.run(
        args, check=True, text=True, capture_output=True, **kwargs
    ).stdout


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
    scratch = Path(".claude-dev/scratch")
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=scratch) as directory:
        directory = Path(directory).resolve()
        theorems = re.findall(r"^theorem (\w+)", body, re.MULTILINE)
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
            r"'core\.(\w+)' (?:depends on axioms: \[([^\]]*)\]|does not depend on any axioms)",
            output,
        )
        assert len(declarations) == len(theorems), output
        allowed = {"propext", "Classical.choice", "Quot.sound"}
        for name, axioms in declarations:
            assert set(filter(None, map(str.strip, axioms.split(",")))) <= allowed, (
                name,
                axioms,
            )
        mutations = {
            "classification": expected.replace("else .unchanged", "else .regressed", 1),
            "file conservation": expected.replace(
                "files.flatMap (fun (bs, hs) => matchEntries bs hs a r)",
                "files.tail.flatMap (fun (bs, hs) => matchEntries bs hs a r)",
                1,
            ),
        }
        for name, source in mutations.items():
            assert source != expected, f"mutation did not change {name}"
            mutant = directory / "Mutant.lean"
            mutant.write_text(source)
            rejected = subprocess.run(
                ["lean", str(mutant)], check=False, text=True, capture_output=True
            )
            assert rejected.returncode != 0, f"incorrect {name} was accepted"
            assert "error:" in rejected.stdout, rejected.stdout
        print(
            f"Checked {len(theorems)} theorems "
            "and rejected classification and file-conservation mutations"
        )


if __name__ == "__main__":
    main()
