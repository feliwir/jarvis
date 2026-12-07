//! The ONNX networks in `disk/models` (see `tools/fetch-model.sh`)
//! against tract, an ONNX runtime, on the same input; a network that is
//! not there is skipped.

use std::path::PathBuf;

use models::onnx::Network;
use tensor::cpu::Cpu;
use tract_onnx::prelude::*;

fn path(file: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../disk/models")
        .join(file);
    path.exists().then_some(path)
}

/// An input that looks a little like a picture: smooth, 0 to 255.
fn picture(c: usize, h: usize, w: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(c * h * w);
    for ch in 0..c {
        for y in 0..h {
            for x in 0..w {
                let v =
                    ((x as f32 * 0.07 + ch as f32).sin() * (y as f32 * 0.05).cos() + 1.0) * 127.0;
                out.push(v + ((x * 7 + y * 13 + ch * 29) % 17) as f32);
            }
        }
    }
    out
}

fn compare(file: &str, dims: [usize; 4]) {
    let Some(path) = path(file) else {
        eprintln!("{file} is not in disk/models: skipped");
        return;
    };
    let input = picture(dims[1], dims[2], dims[3]);
    let theirs = tract_onnx::onnx()
        .with_ignore_output_shapes(true)
        .with_ignore_value_info(true)
        .model_for_path(&path)
        .unwrap()
        .with_input_fact(0, f32::fact(dims).into())
        .unwrap()
        .into_optimized()
        .unwrap()
        .into_runnable()
        .unwrap();
    let tensor = tract_ndarray::Array4::from_shape_vec(dims, input.clone()).unwrap();
    let expected = theirs.run(tvec!(Tensor::from(tensor).into())).unwrap();
    let cpu = Cpu::new();
    let network = Network::open(&cpu, &path).unwrap();
    let ours = network.run(&cpu, &input, &dims);
    assert_eq!(ours.len(), expected.len());
    for ((ours, theirs), name) in ours.iter().zip(&expected).zip(network.outputs()) {
        let plain = theirs.try_as_plain_ram().unwrap();
        let theirs = plain.as_slice::<f32>().unwrap();
        assert_eq!(ours.dims, expected_dims(theirs.len(), &ours.dims), "{name}");
        assert_eq!(ours.values.len(), theirs.len(), "{name}");
        let largest = theirs.iter().fold(0f32, |m, v| m.max(v.abs())).max(1e-6);
        let worst = ours
            .values
            .iter()
            .zip(theirs)
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        assert!(
            worst <= largest * 1e-3,
            "{file} {name}: off by {worst} where values reach {largest}"
        );
    }
}

fn expected_dims(len: usize, dims: &[usize]) -> Vec<usize> {
    assert_eq!(dims.iter().product::<usize>(), len);
    dims.to_vec()
}

#[test]
fn yunet_finds_what_tract_finds() {
    // Not the 640 × 640 it was made for: any multiple of 32 will do.
    compare("face_detection_yunet_2023mar.onnx", [1, 3, 320, 256]);
}

#[test]
fn sface_describes_as_tract_does() {
    compare("face_recognition_sface_2021dec.onnx", [1, 3, 112, 112]);
}
