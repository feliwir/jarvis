#!/usr/bin/env bash
# Downloads the language models into disk/models, where the data disk is
# made from, each quantised to 4 bits and with its tokenizer: the
# assistant's, Qwen3-4B-Instruct-2507 (about 2.5 GB; unsloth's GGUF, as
# Qwen publishes none of this version) and Qwen2.5-1.5B-Instruct (about
# 1.1 GB, faster; `model=qwen2.5-1.5b` on the kernel command line picks
# it), and SmolLM2-135M-Instruct (8 bits, about 145 MB), a small one for
# quick tests. All are pinned to a revision and checked against a SHA-256.
#
# The next `cargo run-x86` copies new files from disk/ onto the data disk
# (when no other machine has it open).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
models="$root/disk/models"
mkdir -p "$models"

fetch() {
    local url=$1 file=$2 sha=$3
    if [ -f "$models/$file" ] && echo "$sha  $models/$file" | sha256sum --quiet -c -; then
        return
    fi
    echo "fetching $file"
    curl -sSfL -o "$models/$file.partial" "$url"
    echo "$sha  $models/$file.partial" | sha256sum --quiet -c -
    mv "$models/$file.partial" "$models/$file"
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
