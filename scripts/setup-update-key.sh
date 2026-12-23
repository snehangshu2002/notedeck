#!/usr/bin/env bash
# Run once, by the owner of the repository: makes the key that signs updates. NoteDeck installs a
# download only if it was signed with this key.
#   - the private key stays in ~/.tauri/notedeck.key (or $1) and goes into the GitHub secrets
#   - the public key goes into src-tauri/tauri.conf.json, to be committed
# KEEP A BACKUP of the private key and its password. Without them, installed copies never accept
# another update and everyone has to install the next version by hand.
set -euo pipefail
cd "$(dirname "$0")/.."
key=${1:-$HOME/.tauri/notedeck.key}
conf=src-tauri/tauri.conf.json

command -v gh >/dev/null || { echo "The GitHub CLI (gh) is missing" >&2; exit 1; }
gh auth status >/dev/null
if [ -e "$key" ]; then
  echo "Using the key that is already there: $key"
else
  mkdir -p "$(dirname "$key")"
  echo "Choose a password for the new key. You need it again in a moment."
  (umask 077; cargo tauri signer generate -w "$key")
fi

python3 - "$conf" "$key.pub" <<'PY'
import json, re, sys
conf, pub = sys.argv[1], open(sys.argv[2]).read().strip()
text = open(conf, encoding="utf-8").read()
old = json.loads(text)["plugins"]["updater"]["pubkey"]
if old and old != pub:
    sys.exit("tauri.conf.json has another public key. Installed copies trust that one, so it was not replaced.")
text, n = re.subn(r'("pubkey": )"[^"]*"', lambda m: m[1] + json.dumps(pub), text)
assert n == 1
open(conf, "w", encoding="utf-8").write(text)
PY

gh secret set TAURI_SIGNING_PRIVATE_KEY < "$key"
echo "Now the password of the key, for GitHub:"
gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD
echo
echo "Done. Back up $key and its password, then commit $conf."
