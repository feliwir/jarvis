#!/usr/bin/env bash
# Downloads the language models into disk/models, where the data disk is
# made from, each quantised to 4 bits and with its tokenizer: the
# assistant's, Qwen3-4B-Instruct-2507 (about 2.5 GB; unsloth's GGUF, as
# Qwen publishes none of this version) and Qwen2.5-1.5B-Instruct (about
# 1.1 GB, faster; `model=qwen2.5-1.5b` on the kernel command line picks
# it), and SmolLM2-135M-Instruct (8 bits, about 145 MB), a small one for
# quick tests. All are pinned to a revision and checked against a SHA-256.
#
# For describing pictures: SmolVLM2-500M-Video-Instruct (Apache-2.0),
# its language model and its vision encoder (SigLIP and the connector,
# "mmproj") as ggml-org converted them, 8 bits, about 550 MB in all.
#
# For faces: OpenCV's YuNet (finds faces, MIT) and SFace (tells who they
# are, Apache-2.0), and in disk/pictures/portraits public-domain portraits
# from Wikimedia Commons (two of one person, one of another) that the
# face tests use and the image viewer can be tried on.
#
# The next `cargo run-x86` copies new files from disk/ onto the data disk
# (when no other machine has it open).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
models="$root/disk/models"
mkdir -p "$models"

portraits="$root/disk/pictures/portraits"
mkdir -p "$portraits"

# fetch URL FILE SHA256 [FOLDER]: into FOLDER (disk/models if not given).
fetch() {
    local url=$1 file=$2 sha=$3 dir=${4:-$models}
    if [ -f "$dir/$file" ] && echo "$sha  $dir/$file" | sha256sum --quiet -c -; then
        return
    fi
    echo "fetching $file"
    curl -sSfL -A "jarvis-fetch-model" -o "$dir/$file.partial" "$url"
    echo "$sha  $dir/$file.partial" | sha256sum --quiet -c -
    mv "$dir/$file.partial" "$dir/$file"
}

fetch https://huggingface.co/unsloth/Qwen3-4B-Instruct-2507-GGUF/resolve/a06e946bb6b655725eafa393f4a9745d460374c9/Qwen3-4B-Instruct-2507-Q4_K_M.gguf \
    qwen3-4b-instruct-2507-q4_k_m.gguf \
    3605803b982cb64aead44f6c1b2ae36e3acdb41d8e46c8a94c6533bc4c67e597
fetch https://huggingface.co/Qwen/Qwen3-4B-Instruct-2507/resolve/cdbee75f17c01a7cc42f958dc650907174af0554/tokenizer.json \
    qwen3-4b-instruct-2507-tokenizer.json \
    aeb13307a71acd8fe81861d94ad54ab689df773318809eed3cbe794b4492dae4
fetch https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/91cad51170dc346986eccefdc2dd33a9da36ead9/qwen2.5-1.5b-instruct-q4_k_m.gguf \
    qwen2.5-1.5b-instruct-q4_k_m.gguf \
    6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e
fetch https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct/resolve/989aa7980e4cf806f80c7fef2b1adb7bc71aa306/tokenizer.json \
    qwen2.5-1.5b-instruct-tokenizer.json \
    c0382117ea329cdf097041132f6d735924b697924d6f6fc3945713e96ce87539
fetch https://huggingface.co/bartowski/SmolLM2-135M-Instruct-GGUF/resolve/09816acd5d99df7be770d85ea30822623dab342c/SmolLM2-135M-Instruct-Q8_0.gguf \
    smollm2-135m-instruct-q8_0.gguf \
    5a1395716f7913741cc51d98581b9b1228d80987a9f7d3664106742eb06bba83
fetch https://huggingface.co/HuggingFaceTB/SmolLM2-135M-Instruct/resolve/12fd25f77366fa6b3b4b768ec3050bf629380bac/tokenizer.json \
    smollm2-135m-instruct-tokenizer.json \
    9ca9acddb6525a194ec8ac7a87f24fbba7232a9a15ffa1af0c1224fcd888e47c
fetch https://huggingface.co/ggml-org/SmolVLM2-500M-Video-Instruct-GGUF/resolve/ccd7aae53bcb1997355c2f094959e72b3642ce17/SmolVLM2-500M-Video-Instruct-Q8_0.gguf \
    smolvlm2-500m-q8_0.gguf \
    6f67b8036b2469fcd71728702720c6b51aebd759b78137a8120733b4d66438bc
fetch https://huggingface.co/ggml-org/SmolVLM2-500M-Video-Instruct-GGUF/resolve/ccd7aae53bcb1997355c2f094959e72b3642ce17/mmproj-SmolVLM2-500M-Video-Instruct-Q8_0.gguf \
    smolvlm2-500m-mmproj-q8_0.gguf \
    921dc7e259f308e5b027111fa185efcbf33db13f6e35749ddf7f5cdb60ef520b
fetch https://huggingface.co/HuggingFaceTB/SmolVLM2-500M-Video-Instruct/resolve/4cde9d208e19519c36917aa170fffc7e381aa0ad/tokenizer.json \
    smolvlm2-500m-tokenizer.json \
    5ece781dc8d2b2f3e2f289ca0ae50b17cfc27dd27bfe7971bb8241e0b964331a
fetch https://huggingface.co/opencv/face_detection_yunet/resolve/3cc26e7f1014a5ee5d74a42acee58bafc9d0a310/face_detection_yunet_2023mar.onnx \
    face_detection_yunet_2023mar.onnx \
    8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4
fetch https://huggingface.co/opencv/face_recognition_sface/resolve/3d7082438a6e4551e840c9b2bb60b71e8da4b524/face_recognition_sface_2021dec.onnx \
    face_recognition_sface_2021dec.onnx \
    0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79
fetch https://upload.wikimedia.org/wikipedia/commons/8/8d/President_Barack_Obama.jpg \
    obama-2012.jpg \
    744dd848fbb0584229169e01c4944664957c62495fb9e8af514a088ebca43e19 "$portraits"
fetch https://upload.wikimedia.org/wikipedia/commons/5/5d/Barack_Obama_family_portrait_2011.jpg \
    obama-family-2011.jpg \
    eb5a6a6a217c8b7bb398088789843e41ea3df28d91bbeffe8653ec645b83038c "$portraits"
fetch https://upload.wikimedia.org/wikipedia/commons/6/68/Joe_Biden_presidential_portrait.jpg \
    biden-2021.jpg \
    563f24c3a1a7392bb7f96831ba0ee8e7d53755ac9c053e9eeb520530542cc051 "$portraits"
