#!/usr/bin/env bash
set -euo pipefail

binary=${1:-src-tauri/tools/ff/ffmpeg}
version_output=$("$binary" -version 2>&1)
configuration=$(printf '%s\n' "$version_output" | sed -n 's/^configuration: //p')

if [[ -z "$configuration" ]]; then
  echo "Cannot read FFmpeg configure flags from $binary" >&2
  exit 1
fi
if grep -Eq -- '--enable-(gpl|nonfree)|--enable-lib(x264|x265|fdk-aac)' <<<"$configuration"; then
  echo "Release blocked: GPL/nonfree FFmpeg configuration detected" >&2
  exit 1
fi
for required in --disable-gpl --disable-nonfree --enable-ffmpeg --enable-ffprobe; do
  if [[ "$configuration" != *"$required"* ]]; then
    echo "Release blocked: missing FFmpeg flag $required" >&2
    exit 1
  fi
done
filters=$("$binary" -hide_banner -filters 2>/dev/null)
# scale and thumbnail are what the contact sheet decodes with. An LGPL rebuild
# that quietly drops one turns every clip into "no frame produced" — a wording
# about the archive that would be a lie about the build.
for required_filter in ebur128 blackdetect freezedetect scale thumbnail; do
  if ! grep -Eq "[[:space:]]${required_filter}[[:space:]]" <<<"$filters"; then
    echo "Release blocked: missing FFmpeg filter $required_filter" >&2
    exit 1
  fi
done
encoders=$("$binary" -hide_banner -encoders 2>/dev/null)
if ! grep -Eq "[[:space:]]mjpeg[[:space:]]" <<<"$encoders"; then
  echo "Release blocked: missing FFmpeg encoder mjpeg" >&2
  exit 1
fi

echo "FFmpeg license gate passed"
