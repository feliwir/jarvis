//! Writes the manual page, calculator.1), from the command line's
//! definition, for cook to install (see tools/cook).
#![allow(dead_code)]

include!("src/cli.rs");

fn main() {
    println!("cargo:rerun-if-changed=src/cli.rs");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("man");
    std::fs::create_dir_all(&out).unwrap();
    let mut page = std::fs::File::create(out.join("calculator.1")).unwrap();
    clap_mangen::Man::new(<Cli as clap::CommandFactory>::command())
        .render(&mut page)
        .unwrap();
}
