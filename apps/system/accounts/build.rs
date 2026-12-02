//! Writes the manual pages of the account programs (login(1), passwd(1),
//! su(1), useradd(8), userdel(8), id(1)) from their command lines'
//! definitions, for cook to install (see tools/cook).
#![allow(dead_code)]

include!("src/cli.rs");

fn page<C: clap::CommandFactory>(name: &str, section: &str) {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("man");
    std::fs::create_dir_all(&out).unwrap();
    let mut file = std::fs::File::create(out.join(format!("{name}.{section}"))).unwrap();
    clap_mangen::Man::new(C::command())
        .section(section)
        .render(&mut file)
        .unwrap();
}

fn main() {
    println!("cargo:rerun-if-changed=src/cli.rs");
    page::<Login>("login", "1");
    page::<Passwd>("passwd", "1");
    page::<Su>("su", "1");
    page::<Id>("id", "1");
    // Administration: section 8, as on Linux.
    page::<Useradd>("useradd", "8");
    page::<Userdel>("userdel", "8");
}
