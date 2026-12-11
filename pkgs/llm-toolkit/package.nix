# llm-toolkit: the `llm` binary (daemon + TUI + OCR client). Two modules, one
# service: a request-queueing proxy for the e-INFRA LLM endpoint, and an
# on-demand local OCR queue. Service: home.nix (systemd.user.services.llm-toolkit).
# Design, settings and operation: docs/LLM-TOOLKIT.md.
#
# Only the pure unit tests run in the build. The integration tests
# (crates/proxy/tests) open sockets and depend on timing, and a flaky failure
# would otherwise block `rebuild` and the weekly auto-update; run them with
# `cargo test` inside `nix-shell` in this directory.
{ lib, rustPlatform, makeWrapper, poppler-utils }:

rustPlatform.buildRustPackage {
  pname = "llm-toolkit";
  version = "0.1.0";

  # Keep target/ and the dev shell out of the source, so editing them does not
  # rebuild the package.
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./crates ];
  };
  cargoLock.lockFile = ./Cargo.lock;

  cargoTestFlags = [ "--workspace" "--lib" ];

  nativeBuildInputs = [ makeWrapper ];

  postInstall = ''
    # pdfinfo/pdftotext/pdfimages/pdftoppm for `llm ocr pdf`
    wrapProgram $out/bin/llm --prefix PATH : ${lib.makeBinPath [ poppler-utils ]}
    # The old CLI's name and arguments (`local-ocr image|pdf PATH`) still work.
    makeWrapper $out/bin/llm $out/bin/local-ocr --add-flags ocr
  '';

  meta = {
    description = "Local LLM toolkit: queueing proxy and on-demand OCR in one low-idle daemon";
    mainProgram = "llm";
    platforms = lib.platforms.linux;
  };
}
