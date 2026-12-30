#!/usr/bin/env bash
# Writes the release page text for a tag: an introduction and a downloads table.
# Usage: release-notes.sh <tag> <repository> <dist-folder>
set -euo pipefail

tag=$1
repository=$2
dist=$3
base="https://github.com/$repository/releases/download/$tag"

size() {
  awk -v bytes="$(wc -c < "$1")" 'BEGIN { printf "%.1f MB", bytes / 1048576 }'
}

row() {
  local platform=$1 file=$2 notes=$3
  if [[ -f "$dist/$file" ]]; then
    echo "| $platform | [$file]($base/$file) | $(size "$dist/$file") | $notes |"
  fi
}

cat <<EOF
XML Editor opens and edits very large XML files as tables, and compares very large files of any text format. Each download is a single file with no installer.

## Downloads

| Platform | File | Size | Notes |
| --- | --- | --- | --- |
EOF
row "Windows 10 and 11 (x64)" xml-editor-windows-x64.exe "Most Windows PCs."
row "Windows 11 on ARM" xml-editor-windows-arm64.exe "Surface Pro X and other ARM devices."
row "Linux (x64)" xml-editor-linux-x64.tar.gz "Most Linux PCs."
row "Linux (ARM64)" xml-editor-linux-arm64.tar.gz "Raspberry Pi 4 and later, ARM laptops."
row "macOS 11 and later" xml-editor-macos-universal.zip "Universal app for Apple silicon and Intel Macs."

cat <<EOF

[SHA256SUMS.txt]($base/SHA256SUMS.txt) lists a checksum for each file.

Windows may show a SmartScreen warning because the file is new and unsigned: choose **More info**, then **Run anyway**. On macOS, Control-click the app and choose **Open** the first time.
EOF
