"""Build the viewer and the session check once for all desktops."""

import json
import subprocess
import sys
from pathlib import Path

viewer = "jetkvm-desktop"
check = "session"
build = subprocess.run(
    [
        *("cargo", "build", "--locked", "--package", viewer),
        *("--bin", viewer, "--example", check),
        *("--message-format", "json-render-diagnostics"),
    ],
    stdout=subprocess.PIPE,
    text=True,
)
if build.returncode != 0:
    print("inconclusive: the viewer or the check does not build", file=sys.stderr)
    sys.exit(3)

# A configured build.target changes where Cargo puts the executables.
programs = {}
for line in build.stdout.splitlines():
    artifact = json.loads(line)
    if artifact.get("executable"):
        programs[artifact["target"]["name"]] = artifact["executable"]

output = Path("target/e2e-bin")
output.mkdir(parents=True, exist_ok=True)
for name in (viewer, check):
    subprocess.run(["strip", "-o", output / name, programs[name]], check=True)
