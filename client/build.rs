use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/izleme.rc");
    println!("cargo:rerun-if-changed=assets/izleme.ico");
    println!("cargo:rerun-if-changed=assets/icon_64.rgba");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = manifest_dir.join("assets").join("izleme.rc");
    let res_path = out_dir.join("izleme.res");

    let status = Command::new("rc.exe")
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg={}", res_path.display());
        }
        Ok(s) => {
            println!("cargo:warning=rc.exe ikon kaynağını derleyemedi (çıkış kodu: {s})");
        }
        Err(e) => {
            println!("cargo:warning=rc.exe bulunamadı, varsayılan ikon kullanılacak ({e})");
        }
    }
}
