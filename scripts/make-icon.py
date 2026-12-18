#!/usr/bin/env python3
"""Genera los iconos de Streamo para macOS (.icns), Windows (.ico) y Linux (PNG hicolor)
a partir de la imagen maestra `resources/logo.png` (o `--source <ruta>`).

Requiere Pillow (`pip install pillow`). En macOS usa `iconutil` si está disponible y en
Linux/Windows usa el escritor ICNS nativo de Pillow.

Uso:
  ./scripts/make-icon.py                    # regenera todos los formatos en resources/
  ./scripts/make-icon.py --source Logo.png  # usa una imagen maestra alternativa
  ./scripts/make-icon.py preview.png        # guarda una vista previa 1024x1024
"""
import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

from PIL import Image

MASTER_SIZE = 1024
ICNS_SIZES = (16, 32, 64, 128, 256, 512, 1024)
ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
LINUX_PNG_SIZES = (16, 32, 48, 64, 128, 256, 512)


def load_master(source: Path) -> Image.Image:
    """Carga la imagen fuente como RGBA cuadrada de 1024x1024 sin deformarla."""
    with Image.open(source) as raw:
        rgba = raw.convert("RGBA")
        w, h = rgba.size
        if w != h:
            side = max(w, h)
            canvas = Image.new("RGBA", (side, side), (0, 0, 0, 0))
            canvas.paste(rgba, ((side - w) // 2, (side - h) // 2))
            rgba = canvas
        if rgba.size != (MASTER_SIZE, MASTER_SIZE):
            rgba = rgba.resize((MASTER_SIZE, MASTER_SIZE), Image.Resampling.LANCZOS)
        return rgba


def build_macos_icns(master: Image.Image, out: Path) -> str:
    """Genera resources/AppIcon.icns usando `iconutil` (macOS) o Pillow (Linux/Windows)."""
    out.parent.mkdir(parents=True, exist_ok=True)
    iconutil = shutil.which("iconutil")
    if iconutil:
        with tempfile.TemporaryDirectory() as tmp:
            iconset = Path(tmp) / "AppIcon.iconset"
            iconset.mkdir()
            for size in (16, 32, 128, 256, 512):
                for scale in (1, 2):
                    px = size * scale
                    img = master if px == MASTER_SIZE else master.resize((px, px), Image.Resampling.LANCZOS)
                    img.save(iconset / f"icon_{size}x{size}{'@2x' if scale == 2 else ''}.png")
            subprocess.run([iconutil, "-c", "icns", str(iconset), "-o", str(out)], check=True)
        return "iconutil"

    master.save(out, format="ICNS", sizes=[(s, s) for s in ICNS_SIZES])
    return "pillow"


def build_windows_ico(master: Image.Image, out: Path) -> None:
    """Genera resources/windows/streamo.ico con todas las resoluciones estándar de Windows."""
    out.parent.mkdir(parents=True, exist_ok=True)
    master.save(out, format="ICO", sizes=[(s, s) for s in ICO_SIZES])


def build_linux_pngs(master: Image.Image, linux_dir: Path) -> list[Path]:
    """Genera PNGs hicolor estándar de Freedesktop + PNG de 512x512 para AppImage."""
    written: list[Path] = []
    for size in LINUX_PNG_SIZES:
        dst = linux_dir / "icons" / "hicolor" / f"{size}x{size}" / "apps" / "streamo.png"
        dst.parent.mkdir(parents=True, exist_ok=True)
        img = master.resize((size, size), Image.Resampling.LANCZOS)
        img.save(dst, format="PNG", optimize=True)
        written.append(dst)

    top_png = linux_dir / "streamo.png"
    master.resize((512, 512), Image.Resampling.LANCZOS).save(top_png, format="PNG", optimize=True)
    written.append(top_png)
    return written


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description="Genera iconos de Streamo para macOS, Windows y Linux.")
    parser.add_argument(
        "preview",
        nargs="?",
        help="Ruta opcional para guardar solo una vista previa PNG 1024x1024",
    )
    parser.add_argument(
        "--source",
        type=Path,
        default=None,
        help="Imagen fuente (por defecto resources/logo.png, con respaldo a Logo.png)",
    )
    args = parser.parse_args()

    source = args.source
    if source is None:
        candidate = root / "resources" / "logo.png"
        source = candidate if candidate.is_file() else root / "Logo.png"
    if not source.is_file():
        raise SystemExit(f"No se encontró la imagen fuente: {source}")

    master = load_master(source)
    if args.preview:
        master.save(args.preview, format="PNG")
        print(f"Vista previa: {args.preview}")
        return

    icns_path = root / "resources" / "AppIcon.icns"
    ico_path = root / "resources" / "windows" / "streamo.ico"
    linux_dir = root / "resources" / "linux"

    icns_backend = build_macos_icns(master, icns_path)
    build_windows_ico(master, ico_path)
    png_paths = build_linux_pngs(master, linux_dir)

    print(f"macOS (.icns via {icns_backend}): {icns_path}")
    print(f"Windows (.ico, {len(ICO_SIZES)} sizes): {ico_path}")
    print(f"Linux (.png, {len(png_paths)} files): {linux_dir}")


if __name__ == "__main__":
    main()
