//! With the `gpu` feature: compiles the GPU backend's shaders (GLSL, in
//! `shaders/`) to SPIR-V with glslang's `glslangValidator`, one variant
//! per kernel and weight format, and writes the table `spirv.rs` of them
//! into `OUT_DIR` for `src/gpu/shaders.rs` to include.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The weight formats, by the macro their decoder is chosen with.
const FORMATS: [&str; 8] = ["F32", "F16", "BF16", "Q4_0", "Q8_0", "Q4K", "Q5K", "Q6K"];

/// Kernels compiled once per weight format: name, source, defines.
const PER_FORMAT: &[(&str, &str, &[&str])] = &[
    ("MatVec", "matvec.comp", &["MOST=8"]),
    ("MatVec1", "matvec.comp", &["MOST=1"]),
    ("MatTiled", "mat_tiled.comp", &[]),
    ("MatCoop", "mat_coop.comp", &[]),
    ("GetRows", "get_rows.comp", &[]),
    ("Dequant", "dequant.comp", &[]),
];

/// Kernels compiled once: name, source, defines.
const PLAIN: &[(&str, &str, &[&str])] = &[
    ("Add", "binary.comp", &["OP_ADD"]),
    ("Mul", "binary.comp", &["OP_MUL"]),
    ("Scale", "unary.comp", &["OP_SCALE"]),
    ("Silu", "unary.comp", &["OP_SILU"]),
    ("Gelu", "unary.comp", &["OP_GELU"]),
    ("RmsNorm", "rows.comp", &["OP_RMS_NORM"]),
    ("LayerNorm", "rows.comp", &["OP_LAYER_NORM"]),
    ("Softmax", "rows.comp", &["OP_SOFTMAX"]),
    ("Rope", "rope.comp", &[]),
    ("Copy", "copy.comp", &[]),
    ("BatchMatMul", "batch_matmul.comp", &[]),
    ("Attention", "attention.comp", &[]),
    ("AttentionMerge", "attention_merge.comp", &[]),
];

/// A shader to compile: kernel, format, source, defines, output.
type Job = (
    String,
    Option<&'static str>,
    &'static str,
    Vec<String>,
    PathBuf,
);

fn main() {
    println!("cargo::rerun-if-changed=shaders");
    println!("cargo::rerun-if-env-changed=GLSLANG");
    if std::env::var_os("CARGO_FEATURE_GPU").is_none() {
        return;
    }
    let source = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("shaders");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let compiler = std::env::var("GLSLANG").unwrap_or_else(|_| "glslangValidator".into());

    let mut jobs: Vec<Job> = Vec::new();
    for (kernel, file, defines) in PER_FORMAT {
        for format in FORMATS {
            let mut all: Vec<String> = defines.iter().map(|d| d.to_string()).collect();
            all.push(format!("FORMAT_{format}"));
            let name = format!("{kernel}_{format}.spv");
            jobs.push((kernel.to_string(), Some(format), file, all, out.join(name)));
        }
    }
    for (kernel, file, defines) in PLAIN {
        let all = defines.iter().map(|d| d.to_string()).collect();
        jobs.push((
            kernel.to_string(),
            None,
            file,
            all,
            out.join(format!("{kernel}.spv")),
        ));
    }

    // In parallel: glslang takes a moment per variant.
    let failures: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .iter()
            .map(|(_, _, file, defines, output)| {
                let (source, compiler) = (&source, &compiler);
                scope.spawn(move || {
                    let mut command = Command::new(compiler);
                    command
                        .arg("-V")
                        .arg("--target-env")
                        .arg("vulkan1.3")
                        .arg(format!("-I{}", source.display()));
                    for define in defines {
                        command.arg(format!("-D{define}"));
                    }
                    command.arg("-o").arg(output).arg(source.join(file));
                    match command.output() {
                        Ok(result) if result.status.success() => None,
                        Ok(result) => Some(format!(
                            "{file} {defines:?}:\n{}{}",
                            String::from_utf8_lossy(&result.stdout),
                            String::from_utf8_lossy(&result.stderr)
                        )),
                        Err(error) => Some(format!(
                            "{compiler}: {error}. The GPU backend's shaders need glslang \
                             (Debian and Ubuntu: glslang-tools); GLSLANG names another compiler"
                        )),
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().expect("a compiler thread"))
            .collect()
    });
    if !failures.is_empty() {
        panic!("shaders failed to compile:\n{}", failures.join("\n"));
    }

    let mut table = String::from(
        "/// The compiled shaders: kernel name, weight format, SPIR-V.\n\
         pub(super) static SPIRV: &[(&str, Option<&str>, &[u8])] = &[\n",
    );
    for (kernel, format, _, _, output) in &jobs {
        table += &format!(
            "    ({kernel:?}, {format:?}, include_bytes!({:?})),\n",
            output.display().to_string()
        );
    }
    table += "];\n";
    std::fs::write(out.join("spirv.rs"), table).expect("spirv.rs");
}
