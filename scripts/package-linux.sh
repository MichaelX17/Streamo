#!/bin/sh
# Empaqueta Streamo para Linux en dist/:
#   - dist/Streamo-<VERSION>-linux-<ARCH>.tar.gz        archivo portable
#   - dist/streamo_<VERSION>_<DEB_ARCH>.deb             paquete Debian/Ubuntu (si dpkg-deb existe)
#   - dist/Streamo-<VERSION>-linux-<ARCH>.AppImage      AppImage (si appimagetool existe)
#   - *.sha256                                           sumas SHA-256 de cada artefacto
#
# Opciones:
#   --skip-build          no ejecuta `cargo build --release`, reutiliza el binario existente
#   --bin <ruta>          ruta al binario `streamo` (implica --skip-build)
#   --dry-run             permite empaquetar sin STREAMO_TWITCH_CLIENT_ID
#   --tarball-only        genera solo el .tar.gz
#   --deb-only            genera solo el .deb
#   --appimage-only       genera solo el .AppImage
set -eu
cd "$(dirname "$0")/.."

SKIP_BUILD=0
DRY_RUN=0
BIN_PATH="target/release/streamo"
BUILD_TAR=1
BUILD_DEB=1
BUILD_APPIMAGE=1

while [ "$#" -gt 0 ]; do
	case "$1" in
		--skip-build) SKIP_BUILD=1 ;;
		--dry-run) DRY_RUN=1 ;;
		--bin)
			shift
			[ "$#" -gt 0 ] || { echo "Error: --bin requiere una ruta" >&2; exit 2; }
			BIN_PATH="$1"
			SKIP_BUILD=1
			;;
		--tarball-only) BUILD_TAR=1; BUILD_DEB=0; BUILD_APPIMAGE=0 ;;
		--deb-only) BUILD_TAR=0; BUILD_DEB=1; BUILD_APPIMAGE=0 ;;
		--appimage-only) BUILD_TAR=0; BUILD_DEB=0; BUILD_APPIMAGE=1 ;;
		-h|--help)
			sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
			exit 0
			;;
		*)
			echo "Error: opción desconocida: $1" >&2
			exit 2
			;;
	esac
	shift
done

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
RAW_ARCH=$(uname -m)
case "$RAW_ARCH" in
	x86_64|amd64) ARCH="x86_64"; DEB_ARCH="amd64" ;;
	aarch64|arm64) ARCH="aarch64"; DEB_ARCH="arm64" ;;
	*) ARCH="$RAW_ARCH"; DEB_ARCH="$RAW_ARCH" ;;
esac

if [ "$DRY_RUN" -eq 0 ] && [ "$SKIP_BUILD" -eq 0 ]; then
	if [ -z "${STREAMO_TWITCH_CLIENT_ID:-}" ] && ! grep -Eq '^STREAMO_TWITCH_CLIENT_ID=.+' .env.local 2>/dev/null; then
		echo "Error: falta STREAMO_TWITCH_CLIENT_ID (usa --dry-run para empaquetar en local)" >&2
		exit 1
	fi
fi

# Nota: los paquetes envían un único binario `streamo`; el host aislado de plugins OBS
# se lanza automáticamente vía `streamo --obs-host` (`src/main.rs`, `obs-compat/src/client.rs`).
if [ "$SKIP_BUILD" -eq 0 ]; then
	cargo build --release --bin streamo
fi

if [ ! -f "$BIN_PATH" ]; then
	echo "Error: binario no encontrado en $BIN_PATH" >&2
	exit 1
fi

mkdir -p dist

hash_file() {
	file_path="$1"
	file_dir=$(dirname "$file_path")
	file_name=$(basename "$file_path")
	if command -v sha256sum >/dev/null 2>&1; then
		(cd "$file_dir" && sha256sum "$file_name" > "$file_name.sha256")
	else
		(cd "$file_dir" && shasum -a 256 "$file_name" > "$file_name.sha256")
	fi
}

install_common_tree() {
	prefix="$1"
	mkdir -p "$prefix/bin" \
		"$prefix/share/applications" \
		"$prefix/share/metainfo" \
		"$prefix/share/doc/streamo"
	cp "$BIN_PATH" "$prefix/bin/streamo"
	chmod 0755 "$prefix/bin/streamo"
	cp resources/linux/dev.midu.streamo.desktop "$prefix/share/applications/dev.midu.streamo.desktop"
	cp resources/linux/dev.midu.streamo.metainfo.xml "$prefix/share/metainfo/dev.midu.streamo.metainfo.xml"
	cp LICENSE NOTICE.md THIRD_PARTY_LICENSES.md "$prefix/share/doc/streamo/"
	for sz in 16 32 48 64 128 256 512; do
		src_icon="resources/linux/icons/hicolor/${sz}x${sz}/apps/streamo.png"
		if [ -f "$src_icon" ]; then
			mkdir -p "$prefix/share/icons/hicolor/${sz}x${sz}/apps"
			cp "$src_icon" "$prefix/share/icons/hicolor/${sz}x${sz}/apps/streamo.png"
		fi
	done
}

STAGE=$(mktemp -d "${TMPDIR:-/tmp}/streamo-linux-pkg.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT

if [ "$BUILD_TAR" -eq 1 ]; then
	TAR_ROOT="$STAGE/tarball/streamo-$VERSION-linux-$ARCH"
	install_common_tree "$TAR_ROOT"
	TAR_OUT="dist/Streamo-$VERSION-linux-$ARCH.tar.gz"
	tar -C "$STAGE/tarball" -czf "$TAR_OUT" "streamo-$VERSION-linux-$ARCH"
	hash_file "$TAR_OUT"
	echo "Tarball: $TAR_OUT"
fi

if [ "$BUILD_DEB" -eq 1 ]; then
	if command -v dpkg-deb >/dev/null 2>&1; then
		DEB_ROOT="$STAGE/deb"
		mkdir -p "$DEB_ROOT/DEBIAN"
		install_common_tree "$DEB_ROOT/usr"
		INSTALLED_KB=$(du -sk "$DEB_ROOT/usr" | cut -f1)
		cat > "$DEB_ROOT/DEBIAN/control" <<EOF
Package: streamo
Version: $VERSION
Section: video
Priority: optional
Architecture: $DEB_ARCH
Installed-Size: $INSTALLED_KB
Maintainer: Miguel Ángel Durán (midudev) <hola@midu.dev>
Homepage: https://midu.live
Depends: libc6, libfontconfig1, libfreetype6, libvulkan1, libwayland-client0, libx11-6, libxcb1, libxkbcommon0
Recommends: ffmpeg, libpipewire-0.3-0, libpulse0, libfdk-aac2, libspeexdsp1, libwebkit2gtk-4.1-0 | libwebkit2gtk-4.0-37, xdg-desktop-portal
Description: Lightweight live streaming and recording studio
 Native streaming and recording studio with hardware-accelerated wgpu
 compositing, RTMP/RTMPS multistreaming, Twitch Enhanced Broadcasting,
 dual horizontal/vertical canvases, and local MP4/FLV recording.
EOF
		DEB_OUT="dist/streamo_${VERSION}_${DEB_ARCH}.deb"
		dpkg-deb --build --root-owner-group "$DEB_ROOT" "$DEB_OUT" >/dev/null
		hash_file "$DEB_OUT"
		echo "Debian:  $DEB_OUT"
	else
		echo "Aviso: dpkg-deb no está instalado; se omite el paquete .deb" >&2
	fi
fi

if [ "$BUILD_APPIMAGE" -eq 1 ]; then
	APPDIR="$STAGE/Streamo.AppDir"
	install_common_tree "$APPDIR/usr"
	cp resources/linux/dev.midu.streamo.desktop "$APPDIR/dev.midu.streamo.desktop"
	cp resources/linux/streamo.png "$APPDIR/streamo.png"
	ln -sf streamo.png "$APPDIR/.DirIcon"
	cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
set -eu
HERE=$(dirname "$(readlink -f "$0")")
exec "$HERE/usr/bin/streamo" "$@"
EOF
	chmod 0755 "$APPDIR/AppRun"
	if command -v appimagetool >/dev/null 2>&1; then
		APPIMAGE_OUT="dist/Streamo-$VERSION-linux-$ARCH.AppImage"
		ARCH="$ARCH" appimagetool "$APPDIR" "$APPIMAGE_OUT"
		chmod 0755 "$APPIMAGE_OUT"
		hash_file "$APPIMAGE_OUT"
		echo "AppImage: $APPIMAGE_OUT"
	else
		echo "Aviso: appimagetool no está instalado; se omite el .AppImage" >&2
	fi
fi
