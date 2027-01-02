{
  description = "choon, which tells whether an audio file is what its format claims";

  inputs.devkit.url = "github:tetra-fox/devkit";

  outputs = {devkit, ...}: {
    devShells = devkit.lib.eachSystem devkit.lib.systems (
      pkgs: let
        inherit (pkgs) lib;
        toolchain = devkit.lib.toolchain pkgs ./rust-toolchain.toml;
        # wasm-bindgen's program writes JavaScript for the wasm-bindgen crate of its own version
        # alone, so it is the one web/Cargo.toml pins
        wasmBindgen =
          pkgs."wasm-bindgen-cli_${
            lib.replaceStrings ["=" "."] ["" "_"]
            (lib.importTOML ./web/Cargo.toml).dependencies.wasm-bindgen
          }";
        encoders = with pkgs; [
          ffmpeg
          lame
          opus-tools
          vorbis-tools
          fdk-aac-encoder
        ];
      in {
        # the test fixtures build LAME's C source with the shell's compiler and make, and
        # libopus's with CMake
        default = pkgs.mkShell {
          packages = with pkgs; [
            toolchain
            cargo-nextest
            cmake
            just
            git
          ];

          env.RUST_BACKTRACE = "1";
        };

        msrv = pkgs.mkShell {packages = [(devkit.lib.msrv pkgs ./Cargo.toml)];};

        # the encoders samples/make.sh runs
        samples = pkgs.mkShell {packages = encoders;};

        # what stress/make.sh runs beside them: the lossless formats' own programs
        stress = pkgs.mkShell {
          packages =
            encoders
            ++ (with pkgs; [
              flac
              wavpack
              monkeysAudio
              # stress/run.py
              python3
            ]);
        };

        # what corpus/corpus runs: the encoders and decoders its files are made with, and
        # cargo for the reader it builds
        corpus = pkgs.mkShell {
          packages = with pkgs; [
            toolchain
            ffmpeg-full
            lame
            sox
            mpg123
            faad2
            python3
            git
          ];
        };

        fuzz = pkgs.mkShell {
          packages = [
            (devkit.lib.nightly pkgs)
            pkgs.cargo-fuzz
            pkgs.just
          ];
        };

        # what the web recipes run: binaryen for wasm-opt, deno to check the page's types, and
        # wrangler for `just web-deploy`
        web = pkgs.mkShell {
          # wrangler reports its use to its makers unless told not to
          env.WRANGLER_SEND_METRICS = "false";
          # the toolchain `just web` builds the wasm with threads on, named by its path as the
          # shell's own cargo is the stable one
          env.NIGHTLY = "${devkit.lib.nightly pkgs}";

          packages = with pkgs; [
            toolchain
            wasmBindgen
            binaryen
            deno
            wrangler
            just
            git
          ];
        };
      }
    );

    formatter = devkit.formatter;
  };
}
