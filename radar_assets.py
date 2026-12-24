"""Prepare the two Hyundai radar definitions from the selected upstream generator."""
from pathlib import Path
import hashlib
import json
import subprocess
import sys
import tempfile

DBC = Path("opendbc_repo/opendbc/dbc")
NAMES = ("hyundai_kia_mando_front_radar", "hyundai_canfd_radar")


def prepare():
    sys.path.insert(0, str(DBC.resolve() / "generator"))
    from generator import create_dbc
    with tempfile.TemporaryDirectory() as tmp:
        for name in NAMES:
            target = DBC / (name + "_generated.dbc")
            if not target.exists():
                # Avoid running the global generator, which deletes other *.dbc outputs.
                script = Path(tmp) / (name + ".py")
                script.write_bytes((DBC / "generator" / "hyundai" / script.name).read_bytes())
                subprocess.run([sys.executable, str(script)], check=True)
                create_dbc(tmp, name + ".dbc", tmp)
                generated = (Path(tmp) / target.name).read_text(encoding="utf-8")
                if "\nBO_ " not in generated:
                    raise ValueError(f"레이더 정의 누락 / {target}")
                target.write_bytes(("\n".join(line.rstrip() for line in generated.splitlines()).rstrip() + "\n").encode())
            subprocess.run(["git", "add", "-f", "--", str(target)], check=True)
            print("레이더 정의 확인", target.name, target.stat().st_size)


def verify(manifest):
    files = {f["path"]: f["sha256"] for f in json.loads(manifest.read_bytes())["files"]}
    for name in NAMES:
        target = DBC / (name + "_generated.dbc")
        if files.get("rust/bin/radarcan-dbc/" + target.name) != hashlib.sha256(target.read_bytes()).hexdigest():
            raise ValueError(f"레이더 정의 패키지 누락 또는 불일치 / {target}")


if __name__ == "__main__":
    if len(sys.argv) == 1:
        prepare()
    else:
        verify(Path(sys.argv[1]))
