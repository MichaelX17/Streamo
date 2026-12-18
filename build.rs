/// Ajustes que se incrustan al compilar (los leen `option_env!`). No van en el
/// código: cada build usa los suyos, del entorno o de `.env.local` (ignorado por git).
const BUILD_SETTINGS: [&str; 3] =
    ["STREAMO_TWITCH_CLIENT_ID", "STREAMO_YOUTUBE_CLIENT_ID", "STREAMO_YOUTUBE_CLIENT_SECRET"];

fn main() {
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Incrusta Info.plist en el binario para que macOS muestre los diálogos de
        // permisos (cámara, micrófono) también al ejecutar con `cargo run`, sin bundle.
        let plist = root.join("resources/Info.plist");
        println!("cargo:rerun-if-changed={}", plist.display());
        println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{}", plist.display());
    }

    #[cfg(target_os = "windows")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let win_dir = root.join("resources/windows");
        let rc = win_dir.join("streamo.rc");
        for rel in ["streamo.rc", "streamo.ico", "streamo.manifest"] {
            println!("cargo:rerun-if-changed={}", win_dir.join(rel).display());
        }
        let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.4.0".into());
        let core = version.split('-').next().unwrap_or(&version);
        let mut parts = core.split('.');
        let major = parts.next().unwrap_or("0");
        let minor = parts.next().unwrap_or("0");
        let patch = parts.next().unwrap_or("0");
        let macros = [
            format!("STREAMO_VER_MAJOR={major}"),
            format!("STREAMO_VER_MINOR={minor}"),
            format!("STREAMO_VER_PATCH={patch}"),
            format!("STREAMO_VER_STR=\"{version}\""),
        ];
        embed_resource::compile(&rc, &macros).manifest_required().unwrap();
    }

    // Lo que ya viene en el entorno manda sobre `.env.local`. Si el archivo no
    // existe no se vigila (Cargo recompilaría siempre): tras crearlo, `touch build.rs`.
    for key in BUILD_SETTINGS {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let env_file = root.join(".env.local");
    let Ok(text) = std::fs::read_to_string(&env_file) else { return };
    println!("cargo:rerun-if-changed={}", env_file.display());
    for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim().trim_matches('"'));
        if BUILD_SETTINGS.contains(&key) && !value.is_empty() && std::env::var_os(key).is_none() {
            println!("cargo:rustc-env={key}={value}");
        }
    }
}
