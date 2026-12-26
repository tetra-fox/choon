default:
    @just --list

# cargo nextest with the default features, then the doc examples nextest does not run
test:
    cargo nextest run
    cargo test --doc

# formatting, clippy on the library and program with their tests, on the library alone without
# the program, with `serde`, with `testing` and for WebAssembly, and the docs as docs.rs builds
# them
lint:
    cargo fmt --all --check
    cargo fmt --manifest-path fuzz/Cargo.toml --all --check
    cargo fmt --manifest-path corpus/reader/Cargo.toml --all --check
    cargo fmt --manifest-path web/Cargo.toml --all --check
    cargo clippy --all-targets -- -D warnings
    cargo clippy --no-default-features -- -D warnings
    cargo clippy --no-default-features --features serde -- -D warnings
    cargo clippy --no-default-features --features testing -- -D warnings
    cargo clippy --no-default-features --features serde --target wasm32-unknown-unknown -- -D warnings
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --no-default-features --features serde

# the sample files of samples/README.md, written again by the encoders' own programs
samples:
    nix develop .#samples -c samples/make.sh

# the files of stress/README.md, written again by the formats' own programs; `just stress long`
# adds the hours-long ones
stress *ARGS:
    nix develop .#stress -c stress/make.sh {{ ARGS }}

# every stress case through a release build, judged against its expectation
stress-run RESULTS="target/stress.tsv":
    cargo build --release
    nix develop .#stress -c stress/run.py {{ RESULTS }} target/release/choon

# a corpus of files with a known history, made from lossless masters and read: corpus/README.md
corpus *ARGS:
    nix develop .#corpus -c corpus/corpus {{ ARGS }}

# the fuzz recipes need nightly cargo and cargo-fuzz: run them inside `nix develop .#fuzz`

# copy the sample files into fuzz/corpus/<target>, each in full and sampled, with the measures
# and thresholds the example makes, and the stress set's seeds where `just stress` wrote them
fuzz-seed: (lock "fuzz")
    #!/usr/bin/env bash
    set -euo pipefail
    cd fuzz
    for target in $(cargo fuzz list); do mkdir -p "corpus/$target"; done
    # a seed of the targets that read a file: a byte for the coverage, then the file
    seed() {
      for coverage in 0 1; do
        { printf "\\$coverage"; cat "$2"; } > "corpus/$1/$coverage-$(basename "$2")"
      done
    }
    for file in ../src/fixtures/*.{m4a,aac,wv,ape} ../stress/seeds/*; do
      [ -e "$file" ] || continue
      seed any_bytes "$file"
      case $file in
        *.wv) seed wavpack "$file" ;;
        *.ape) seed ape "$file" ;;
        *.dsf | *.dff) seed dsd "$file" ;;
        *he-aac* | *.aac | *aac*.m4a) seed aac "$file" ;;
        *opus*) seed opus "$file" ;;
      esac
    done
    head -c 16384 ../src/fixtures/clip.pcm > corpus/samples/clip
    cargo run --quiet --example seeds -- corpus

# the crate in DIR is a workspace of its own, so its lockfile starts as a copy of the main one:
# it builds against the versions the crate ships with, and cargo adds only its own crates
[private]
lock DIR:
    cp Cargo.lock {{ DIR }}/Cargo.lock

# run one fuzz target, indefinitely unless SECONDS is given. an input that takes a minute is a hang
fuzz TARGET SECONDS="": fuzz-seed
    #!/usr/bin/env bash
    set -euo pipefail
    dict=()
    [ -e "fuzz/dict/{{ TARGET }}.dict" ] && dict=("-dict=fuzz/dict/{{ TARGET }}.dict")
    # under the address sanitizer and compare tracing one grid scan takes minutes, and these
    # targets scan every input
    build=()
    case {{ TARGET }} in samples | thresholds_json) build=(--sanitizer none --no-trace-compares) ;; esac
    cargo fuzz run "${build[@]}" {{ TARGET }} -- -timeout=60 -max_len=65536 "${dict[@]}" \
      {{ if SECONDS == "" { "" } else { "-max_total_time=" + SECONDS } }}

# the web recipes need wasm-bindgen's program, wasm-opt and deno: run them inside
# `nix develop .#web`

# the analyzer as WebAssembly with SIMD, built twice: on one thread into web/page/wasm, and
# with threads over a shared memory into web/page/threads, which takes nightly to build the
# standard library again with atomics. each with the JavaScript wasm-bindgen writes for it, and
# the page of web/page copied into web/dist with its release filled in: web/README.md.
# wasm-opt makes the wasm about a quarter smaller and no faster
web: (lock "web")
    #!/usr/bin/env bash
    set -euo pipefail
    simd="-C target-feature=+simd128"
    # a memory every thread shares, imported so that a worker is given the one its pool has,
    # no larger than 1 GiB, and the symbols wasm-bindgen sets a thread's own storage up with
    shared="-C target-feature=+simd128,+atomics,+bulk-memory -C link-arg=--shared-memory \
      -C link-arg=--import-memory -C link-arg=--max-memory=1073741824 \
      -C link-arg=--export=__wasm_init_tls -C link-arg=--export=__tls_size \
      -C link-arg=--export=__tls_align -C link-arg=--export=__tls_base"
    RUSTFLAGS="$simd" cargo build --manifest-path web/Cargo.toml --lib --release \
      --target wasm32-unknown-unknown
    RUSTFLAGS="$shared" RUSTC="$NIGHTLY/bin/rustc" CARGO_TARGET_DIR=web/target/threads \
      "$NIGHTLY/bin/cargo" build --manifest-path web/Cargo.toml --lib --release \
      --target wasm32-unknown-unknown --features threads -Z build-std=panic_abort,std
    rm -rf web/dist
    for build in wasm threads; do
      built=web/target/wasm32-unknown-unknown/release/choon_web.wasm
      [ $build = threads ] && built=web/target/threads/wasm32-unknown-unknown/release/choon_web.wasm
      rm -rf web/page/$build
      # without the default path the JavaScript names no wasm file, as web/dist has the wasm as
      # base64 alone
      wasm-bindgen --target web --omit-default-module-path --out-dir web/page/$build "$built"
      wasm-opt -O2 web/page/$build/choon_web_bg.wasm -o web/page/$build/choon_web_bg.wasm
      # the wasm as a module the worker imports
      { printf 'export default "'; base64 < web/page/$build/choon_web_bg.wasm | tr -d '\n'; printf '";\n'; } > web/page/$build/choon_web_wasm.js
      mkdir -p web/dist/$build
      cp web/page/$build/choon_web.js web/page/$build/choon_web_wasm.js web/dist/$build/
    done
    # the script each worker of the pool is made from
    cp -r web/page/threads/snippets web/dist/threads/
    cp web/page/page.css web/page/page.js web/page/worker.js web/page/_headers web/dist/
    # the page names its release and links the README at the release's tag. a build of any
    # other checkout says which commit it is of, and links that
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
    ref="v$version" build=""
    if ! git tag --points-at HEAD | grep -qx "$ref"; then
      ref=$(git rev-parse HEAD)
      build=", built from commit $(git rev-parse --short HEAD)"
    fi
    git diff --quiet HEAD || build="$build, with changes not committed"
    sed -e "s|@REPOSITORY@|$(sed -n 's/^repository = "\(.*\)"/\1/p' Cargo.toml)|g" \
      -e "s|@VERSION@|$version|g" \
      -e "s|@REF@|$ref|g" \
      -e "s|@BUILD@|$build|g" \
      web/page/index.html > web/dist/index.html

# the types of the page's JavaScript, from its JSDoc
web-check: web
    deno check --config web/page/deno.json web/page/page.js web/page/worker.js

# web/dist as the archive a release carries and deploy.yml serves
web-archive: web-check
    tar -czf web/choon-web.tar.gz -C web dist

# web/dist as it stands served by Cloudflare as the Worker of web/wrangler.jsonc. wrangler
# reads its token from CLOUDFLARE_API_TOKEN, or asks to log in
web-upload:
    wrangler deploy --config web/wrangler.jsonc

# the page built from the checkout and served
web-deploy: web-check web-upload

# the library alone and the program on the manifest's rust-version
msrv:
    CARGO_TARGET_DIR=target/msrv nix develop .#msrv -c cargo build --locked --no-default-features
    CARGO_TARGET_DIR=target/msrv nix develop .#msrv -c cargo build --locked

# the gate for every push; ci.yml runs it
ci: lint test msrv

# package and build the crate as crates.io would, without uploading; release.yml runs it
publish-check:
    cargo publish --dry-run
