#!/usr/bin/env bash
# Сборка под Linux в Docker. Без аргументов — release-бинарник в dist/linux/.
#   tools/build-linux.sh test     — cargo test
#   tools/build-linux.sh clippy   — cargo clippy -D warnings
#   tools/build-linux.sh bundle   — tauri build (deb, rpm, AppImage) в dist/linux/ с именами как в релизе
#   tools/build-linux.sh shell    — оболочка в контейнере
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
IMAGE=spoteez-presence-linux-build
docker build -q -t "$IMAGE" -f "$ROOT/tools/docker/linux.Dockerfile" "$ROOT/tools/docker" >/dev/null
docker volume create spoteez-presence-cache >/dev/null

run() {
  docker run --rm -i $( [ -t 0 ] && echo -t ) \
    --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -v "$ROOT":/src -v spoteez-presence-cache:/cache \
    -w /src/src-tauri "$IMAGE" bash -c "$1"
}
docker run --rm -v spoteez-presence-cache:/cache alpine sh -c "mkdir -p /cache/cargo /cache/target /cache/npm && chown -R $(id -u):$(id -g) /cache" >/dev/null

mkdir -p "$ROOT/dist/linux"
case "${1:-release}" in
  test)    run "cargo test ${*:2}" ;;
  clippy)  run "cargo clippy --all-targets -- -D warnings" ;;
  shell)   run bash ;;
  bundle)
    ver=$(node -p "const c=require('$ROOT/src-tauri/tauri.conf.json'); c.version.endsWith('.json') ? require(require('path').resolve('$ROOT/src-tauri', c.version)).version : c.version")
    b=/cache/target/release/bundle
    run "cd /src && npm ci --no-audit --no-fund && rm -rf $b/deb $b/rpm $b/appimage && APPIMAGE_EXTRACT_AND_RUN=1 npx tauri build --bundles deb,rpm,appimage \
      && cp $b/deb/*.deb dist/linux/SpoTEEZ-Presence_${ver}_linux_amd64.deb \
      && cp $b/rpm/*.rpm dist/linux/SpoTEEZ-Presence_${ver}_linux_x86_64.rpm \
      && cp $b/appimage/*.AppImage dist/linux/SpoTEEZ-Presence_${ver}_linux_x86_64.AppImage"
    ;;
  release) run "cargo build --release && cp /cache/target/release/spoteez-presence /src/dist/linux/" ;;
  *) echo "unknown command: $1" >&2; exit 2 ;;
esac
