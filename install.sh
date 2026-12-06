#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/512x512/apps"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

SET_DEFAULT=0
UNINSTALL=0

for arg in "$@"; do
  case "$arg" in
    --default) SET_DEFAULT=1 ;;
    --uninstall) UNINSTALL=1 ;;
    -h|--help)
      echo "Usage: ./install.sh [--default] [--uninstall]"
      echo "  --default    Also set rafaga as default viewer for RAF, JPEG, PNG, and WebP"
      echo "  --uninstall  Remove installed binary, icon, and desktop entry"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

refresh_caches() {
  command -v gtk-update-icon-cache >/dev/null 2>&1 && \
    gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" 2>/dev/null || true
  command -v update-desktop-database >/dev/null 2>&1 && \
    update-desktop-database "${APP_DIR}" 2>/dev/null || true
  command -v kbuildsycoca6 >/dev/null 2>&1 && \
    kbuildsycoca6 --noincremental 2>/dev/null || true
}

if [[ "${UNINSTALL}" -eq 1 ]]; then
  rm -f "${BIN_DIR}/rafaga" "${APP_DIR}/rafaga.desktop" \
        "${HOME}/.local/share/icons/hicolor/256x256/apps/rafaga.png" \
        "${ICON_DIR}/rafaga.png"
  refresh_caches
  echo "Uninstalled rafaga from ~/.local."
  exit 0
fi

cd "${SCRIPT_DIR}"

echo "==> Building rafaga (release)..."
cargo build --release

echo "==> Installing binary, icon, and desktop entry..."
mkdir -p "${BIN_DIR}" "${APP_DIR}" "${ICON_DIR}"
install -m 755 "${SCRIPT_DIR}/target/release/rafaga" "${BIN_DIR}/rafaga"
install -m 644 "${SCRIPT_DIR}/assets/logo.png" "${ICON_DIR}/rafaga.png"

sed "s|^Exec=.*|Exec=${BIN_DIR}/rafaga %f|" "${SCRIPT_DIR}/assets/rafaga.desktop" \
  > "${APP_DIR}/rafaga.desktop"

if [[ "${SET_DEFAULT}" -eq 1 ]]; then
  echo "==> Setting rafaga as default viewer for RAF, JPEG, PNG, and WebP..."
  for mime in image/x-fuji-raf image/jpeg image/png image/webp; do
    xdg-mime default rafaga.desktop "${mime}"
  done
fi

refresh_caches

echo ""
echo "Done! Installed to ${BIN_DIR}/rafaga"
if [[ ":${PATH}:" != *":${BIN_DIR}:"* ]]; then
  echo "Note: add ${BIN_DIR} to your PATH to run 'rafaga' from any terminal."
fi
if [[ "${SET_DEFAULT}" -eq 0 ]]; then
  echo "Tip: run './install.sh --default' to associate RAF, JPEG, PNG, and WebP with rafaga."
fi
