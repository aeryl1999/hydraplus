import hashlib
import os
import subprocess
import sys


def file_hash(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        for chunk in iter(lambda: file.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def entries(base, name):
    path = os.path.join(base, name)
    if os.path.islink(path) or not os.path.isdir(path):
        yield name
        return
    for child in os.listdir(path):
        yield from entries(base, name + b"/" + child)


def tree_hash(base, name):
    digest = hashlib.sha256()
    for entry in sorted(entries(base, name)):
        path = os.path.join(base, entry)
        if os.path.islink(path):
            kind, detail = b"l", os.readlink(path)
        else:
            bit = "x" if os.stat(path).st_mode & 0o111 else "-"
            kind, detail = b"f", (bit + file_hash(path)).encode()
        for field in (kind, entry, detail):
            digest.update(field + b"\0")
    return digest.hexdigest()


def main(payload, out, label):
    lines = []
    for name in sorted(os.listdir(os.fsencode(payload))):
        text = os.fsdecode(name)
        asset = os.path.join(out, f"hydraplus-{label}-part-{text}.tar.zst")
        subprocess.run(
            ["tar", "-I", "zstd -19 -T0", "--sort=name", "--owner=0", "--group=0",
             "--numeric-owner", "-cf", asset, "-C", payload, "--", text],
            check=True,
        )
        tree = tree_hash(os.fsencode(payload), name)
        lines.append(f"{tree} {file_hash(asset)} {os.path.getsize(asset)} {text}\n")
    with open(os.path.join(out, f"hydraplus-{label}-parts.txt"), "w") as manifest:
        manifest.writelines(lines)


if __name__ == "__main__":
    main(*sys.argv[1:])
