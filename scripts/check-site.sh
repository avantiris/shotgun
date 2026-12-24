#!/usr/bin/env bash
# Checks that the website (site/) tells the truth about this repository: the
# file it downloads is the one the release workflow uploads, the packages it
# names exist in the flake, and what it links to on its own pages is there.
# Needs only bash, grep and coreutils. Run from the repo root:
#   bash scripts/check-site.sh [<site folder>]
set -euo pipefail
site=${1:-site}
page=$site/index.html
failed=0
fail() { echo "check-site: $*" >&2; failed=1; }

asset=$(grep -oP '^  ASSET: \K\S+' .github/workflows/release.yml)
downloads=$(grep -oP 'releases/latest/download/\K[^"\s<]+' "$page" | sort -u)
[ "$downloads" = "$asset" ] ||
  fail "the page downloads '$downloads', the release workflow uploads '$asset'"

for package in $(grep -oP 'shotgun\.packages\.x86_64-linux\.\K[\w-]+' "$page" | sort -u); do
  grep -qE "^        $package = " flake.nix || fail "flake.nix has no package '$package'"
done

for file in $(grep -oP '(?:src|href)="\K[^"#:]+(?=")' "$page" | sort -u); do
  [ -f "$site/$file" ] || fail "the page uses '$file', which is not in $site/"
done
for id in $(grep -oP 'href="#\K[^"]+' "$page" | sort -u); do
  grep -q "id=\"$id\"" "$page" || fail "the page links to '#$id', which it does not have"
done

cmp -s assets/icon/shotgun.svg "$site/icon.svg" ||
  fail "$site/icon.svg is not assets/icon/shotgun.svg: copy it again"

[ "$failed" = 0 ] && echo "check-site: ok"
exit "$failed"
