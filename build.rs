use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("output directory"));
    let source = manifest.join("drivers/ahci/src/main.rs");
    let linker = manifest.join("drivers/ahci/linker.ld");
    let output = out_dir.join("ahci-driver.elf");
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());

    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed={}", linker.display());
    println!(
        "cargo:rerun-if-changed={}",
        manifest.join("assets/cacert.pem").display()
    );

    let status = Command::new(&rustc)
        .current_dir(&manifest)
        .arg("--edition=2024")
        .arg("--target=x86_64-unknown-none")
        .arg("--crate-type=bin")
        .arg("-C")
        .arg("panic=abort")
        .arg("-C")
        .arg("opt-level=s")
        .arg("-C")
        .arg("relocation-model=static")
        .arg("-C")
        .arg("no-redzone=yes")
        .arg("-C")
        .arg(format!("link-arg=-T{}", linker.display()))
        .arg(source)
        .arg("-o")
        .arg(&output)
        .status()
        .expect("failed to invoke rustc for standalone AHCI driver");
    assert!(
        status.success(),
        "standalone AHCI Ring 3 driver build failed"
    );
    println!("cargo:rustc-env=AHCI_DRIVER_ELF={}", output.display());

    let shell_source = manifest.join("sawitos/src/main.rs");
    let shell_linker = manifest.join("sawitos/linker.ld");
    let shell_output = out_dir.join("sawitos-shell.elf");
    println!("cargo:rerun-if-changed={}", shell_source.display());
    println!("cargo:rerun-if-changed={}", shell_linker.display());

    let shell_status = Command::new(&rustc)
        .current_dir(&manifest)
        .arg("--edition=2024")
        .arg("--target=x86_64-unknown-none")
        .arg("--crate-type=bin")
        .arg("-C")
        .arg("panic=abort")
        .arg("-C")
        .arg("opt-level=s")
        .arg("-C")
        .arg("relocation-model=static")
        .arg("-C")
        .arg("no-redzone=yes")
        .arg("-C")
        .arg(format!("link-arg=-T{}", shell_linker.display()))
        .arg("-C")
        .arg("link-arg=--gc-sections")
        .arg(shell_source)
        .arg("-o")
        .arg(&shell_output)
        .status()
        .expect("failed to invoke rustc for SawitOS shell");
    assert!(shell_status.success(), "SawitOS shell ELF build failed");
    println!(
        "cargo:rustc-env=SAWITOS_SHELL_ELF={}",
        shell_output.display()
    );
}
