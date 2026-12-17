#!/usr/bin/env bash
# GitHub-hosted Linux x64 runners. Keep the binary outside the checkout.
set -euo pipefail

version=8.30.1
sha256=551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
curl --fail --silent --show-error --location --retry 3 \
  "https://github.com/gitleaks/gitleaks/releases/download/v${version}/gitleaks_${version}_linux_x64.tar.gz" \
  --output "$dir/gitleaks.tar.gz"
echo "$sha256  $dir/gitleaks.tar.gz" | sha256sum --check
tar -xzf "$dir/gitleaks.tar.gz" -C "$dir" gitleaks

# Include every reachable commit and the resulting merge diff on pull requests.
"$dir/gitleaks" git --redact --log-opts="HEAD --diff-merges=first-parent" .
