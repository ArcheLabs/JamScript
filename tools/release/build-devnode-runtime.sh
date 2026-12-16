#!/usr/bin/env bash
set -euo pipefail

source_root="$(cd -- "${1:?JamScript source directory required}" && pwd -P)"
out="$(cd -- "${2:?runtime output directory required}" && pwd -P)"
release_version="${3:?release version required}"
jams_binary="$(realpath "${4:?built JamScript CLI required}")"
runtime="jams-devnode-${release_version#v}"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
python="${JAMSCRIPT_DEVNODE_BUILD_PYTHON:-/usr/bin/python3}"
"$python" -c 'import sys; assert sys.version_info[:2] == (3, 12), "DevNode release requires CPython 3.12"'
"$python" -m venv "$work/venv"
"$work/venv/bin/python" -m pip install --only-binary=:all: --require-hashes \
  -r "$source_root/tools/release/devnode-runtime-requirements.txt"

(
  cd "$source_root"
  env -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS "$jams_binary" native build examples/jam-native-counter/service.ts --output "$work/counter"
)
"$work/venv/bin/python" -m PyInstaller --noconfirm --onefile --name "$runtime" \
  --paths "$source_root/tools/jam-native" --add-data "$work/counter:counter" \
  --distpath "$out" --workpath "$work/build" --specpath "$work" \
  "$source_root/tools/jambda-probe/dev.py"
test -x "$out/$runtime"

"$work/venv/bin/python" - "$out/$runtime.licenses.txt" <<'PY'
from importlib.metadata import distributions
from pathlib import Path
import sys

with Path(sys.argv[1]).open("w", encoding="utf-8") as notices:
    for package in sorted(distributions(), key=lambda p: p.metadata["Name"].lower()):
        print(f'\n=== {package.metadata["Name"]} {package.version} ===', file=notices)
        for entry in package.files or []:
            if entry.name.upper().startswith(("LICENSE", "COPYING", "NOTICE", "COPYRIGHT")):
                text = package.locate_file(entry)
                if text.is_file():
                    print(text.read_text(encoding="utf-8", errors="replace"), file=notices)
    for path in sorted(Path("/usr/share/doc").glob("*/copyright")):
        if path.parent.name in {
            "python3.12", "libpython3.12-stdlib", "libssl3t64", "libsqlite3-0",
            "libbz2-1.0", "libexpat1", "libffi8", "liblzma5", "libzstd1",
            "libreadline8t64", "libtinfo6", "zlib1g",
        }:
            print(f"\n=== {path.parent.name} ===", file=notices)
            print(path.read_text(encoding="utf-8", errors="replace"), file=notices)
PY
