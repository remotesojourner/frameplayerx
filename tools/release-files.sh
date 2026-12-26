#!/usr/bin/env bash
# Prints the start of a release's page: which of its files is for what.
#
# Usage: tools/release-files.sh <tag> <whether it is a beta: true|false>
set -euo pipefail
tag="$1"
beta="$2"
repo="https://github.com/${GITHUB_REPOSITORY:-remotesojourner/frameplayerx}"
files="$repo/releases/download/$tag"
guide="$repo/blob/$tag/docs/USER-GUIDE.md"

linux="[frameplayerx-pc-${tag#v}-linux.zip]($files/frameplayerx-pc-${tag#v}-linux.zip)"
if [ "$beta" = true ]; then
  # The Desktop Mode installer's file and the plain command install the latest
  # stable release.
  headset="In Desktop Mode, open Konsole and paste \`curl -fsSL https://frameplayerx.org.uk/install.sh \\| bash -s -- --beta\`"
  option=", with \`--channel beta\`"
else
  linux="The [install command]($guide#linux-pc), or $linux"
  headset="[Install-FramePlayerX.desktop]($files/Install-FramePlayerX.desktop), in the headset's Desktop Mode"
  option=
fi

cat <<EOF
### Which file do I need?

| To install on | Use |
|---|---|
| **A Windows PC**, to stream to the headset | [FramePlayerX-PC-Setup-${tag#v}.exe]($files/FramePlayerX-PC-Setup-${tag#v}.exe) |
| **A Linux PC**, to stream to the headset | $linux |
| **The headset** | $headset |
| **The headset**, from a PC's terminal | frameplayerx-headset-install for [Windows]($files/frameplayerx-headset-install-windows-x86_64.exe), [Linux]($files/frameplayerx-headset-install-linux-x86_64) or [Mac]($files/frameplayerx-headset-install-macos-arm64)$option |

Already have FramePlayerX? Update it under **Settings › Updates**. The [user guide]($guide#install) has the steps for each.

EOF
