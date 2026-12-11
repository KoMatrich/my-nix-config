# Local proxy in front of llm.ai.e-infra.cz that queues requests so opencode
# never exceeds the per-key max_parallel_requests limit. Service: home.nix
# (systemd.user.services.einfra-gate). Design and rollout: docs/EINFRA-GATE.md.
#
# Tests: node --test pkgs/einfra-gate/gate.test.mjs (timing-based, so not run
# in the build: a flaky failure would otherwise block rebuild and autoupdate).
{ lib, stdenvNoCC, nodejs, makeWrapper }:

stdenvNoCC.mkDerivation {
  pname = "einfra-gate";
  version = "1.1.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [ ./gate.mjs ./top.mjs ];
  };

  nativeBuildInputs = [ makeWrapper ];
  dontBuild = true;

  installPhase = ''
    runHook preInstall
    install -Dm444 gate.mjs $out/lib/einfra-gate/gate.mjs
    install -Dm444 top.mjs $out/lib/einfra-gate/top.mjs
    makeWrapper ${lib.getExe nodejs} $out/bin/einfra-gate \
      --add-flags $out/lib/einfra-gate/gate.mjs
    # terminal view of /_gate/stats
    makeWrapper ${lib.getExe nodejs} $out/bin/einfra-gate-top \
      --add-flags $out/lib/einfra-gate/top.mjs
    runHook postInstall
  '';

  meta = {
    description = "Queueing proxy that keeps opencode under e-INFRA's parallel request limit";
    mainProgram = "einfra-gate";
    platforms = lib.platforms.linux;
  };
}
