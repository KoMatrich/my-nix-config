# Wispr Flow (voice dictation) — official Linux early-access AppImage, wrapped
# for NixOS instead of using `curl … | bash` (which writes into ~/.local).
#
# Version + sha256 are pinned from the vendor feed
#   https://dl.wisprflow.com/wispr-flow/linux/x64/latest.json
# (the feed is Ed25519-signed by Wispr; here the sha256 pin replaces that
# check). The app updates itself in-app on other distros — here a new version
# means bumping `version` and `hash` below.
{ lib, appimageTools, fetchurl }:

let
  pname = "wispr-flow";
  version = "1.6.1785";

  src = fetchurl {
    url = "https://dl.wisprflow.com/wispr-flow/linux/x64/WisprFlow-${version}-x64.AppImage";
    # sha256 from latest.json: 70cedaf699ea3f248d844267e289bf460bd715b67132e88710b10533f61938e5
    hash = "sha256-cM7a9pnqPySNhEJn4om/RgvXFbZxMuiHELEFM/YZOOU=";
  };

  contents = appimageTools.extract { inherit pname version src; };
in
appimageTools.wrapType2 {
  inherit pname version src;

  extraInstallCommands = ''
    # Desktop entry + icon from the AppImage so it shows up in the GNOME menu.
    mkdir -p $out/share
    cp -r ${contents}/usr/share/icons $out/share/ 2>/dev/null || true
    for f in ${contents}/*.desktop; do
      install -Dm644 "$f" "$out/share/applications/$(basename "$f")"
    done
    substituteInPlace $out/share/applications/*.desktop \
      --replace-quiet "Exec=AppRun" "Exec=$out/bin/${pname}" \
      --replace-quiet "Exec=WisprFlow.AppImage" "Exec=$out/bin/${pname}"
  '';

  meta = {
    description = "Wispr Flow voice dictation (Linux early access)";
    homepage = "https://wisprflow.ai";
    license = lib.licenses.unfree;
    platforms = [ "x86_64-linux" ];
    mainProgram = pname;
  };
}
