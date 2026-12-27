#!/usr/bin/env python3
"""Stop a release image that has something private or not ours in it.

  release-check.py image.img

Looks for the WiFi and ssh keys of this checkout, private keys, and the firmware that only its
owners may hand out, if this checkout has them. Every file system in the image keeps small files
and the blocks of large ones as they are, so a search through the bytes finds them.
"""
import json, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
FW = os.path.join(HERE, "../../../driver/firmware")


def main(path):
    d = open(path, "rb").read()
    bad = []

    def look(what, needle):
        if len(needle) >= 5 and needle in d:
            bad.append(what)

    if os.path.exists(f"{HERE}/wifi.conf"):
        for k, v in re.findall(r"^\s*(?:export )?(\w+)=(.*)$", open(f"{HERE}/wifi.conf").read(), re.M):
            look(k, v.strip().strip("\"'").encode())
    if os.path.exists(f"{HERE}/ssh_authorized_keys"):
        for line in open(f"{HERE}/ssh_authorized_keys"):
            if len(line.split()) > 1:
                look("ssh key", line.split()[1].encode())
    # A whole one; ssh's programs have the first line alone in them.
    if re.search(rb"-----BEGIN [A-Z ]*PRIVATE KEY-----\n[A-Za-z0-9+/=]{40}", d):
        bad.append("a private key")
    checked = 0
    for f in json.load(open(f"{FW}/recipe.json"))["files"]:
        p = os.path.join(FW, f["name"])
        if os.path.exists(p):
            b = open(p, "rb").read()
            # A stretch that is this file's own, not zeros or a pattern.
            for at in range(0, len(b) - 512, 512):
                if len(set(b[at:at + 512])) >= 32:
                    look(f["name"], b[at:at + 512])
                    checked += 1
                    break
    if b"network={" in d and re.search(rb"\n\s*psk=\"[^\"]{8,63}\"\n", d):
        bad.append("a WiFi password")
    if bad:
        sys.exit(f"{path}: NOT for release, it has: {', '.join(sorted(set(bad)))}")
    print(f"{path}: clean ({checked} firmware files looked for)")


if __name__ == "__main__":
    main(sys.argv[1])
