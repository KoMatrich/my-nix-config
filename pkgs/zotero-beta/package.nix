# Zotero 11 beta, repackaged from the upstream Linux tarball.
#
# Why: every Zotero 10 release (and so nixpkgs' `zotero` in 26.11) runs on a
# bundled Firefox ESR 140, which went end-of-life on 2026-10-13. Zotero 11
# moves to Firefox ESR 153, but is only out as a beta so far. Once Zotero 11
# is final and in nixpkgs, delete this directory and go back to pkgs.zotero.
#
# Update: take the redirect target of
#   https://www.zotero.org/download/client/dl?channel=beta&platform=linux-x86_64
# and set `version` to the part between /beta/ and the file name (URL-decoded,
# e.g. 11.0-beta.15+738790170); set `hash` to lib.fakeHash and build once to
# get the real one. Beta builds update themselves inside the app only when
# they can write to their own directory, which the store prevents, so bumps
# happen here.
{
  lib,
  stdenv,
  fetchurl,
  wrapGAppsHook3,
  makeDesktopItem,
  atk,
  cairo,
  dbus-glib,
  gdk-pixbuf,
  glib,
  gtk3,
  libGL,
  libva,
  libx11,
  libxcomposite,
  libxcursor,
  libxdamage,
  libxext,
  libxfixes,
  libxi,
  libxrandr,
  libxtst,
  libxcb,
  libgbm,
  pango,
  pciutils,
  alsa-lib,
  libpulseaudio,
}:

stdenv.mkDerivation (finalAttrs: {
  pname = "zotero-beta";
  version = "11.0-beta.15+738790170";

  src = fetchurl {
    url = "https://download.zotero.org/client/beta/${lib.escapeURL finalAttrs.version}/Zotero-${lib.escapeURL finalAttrs.version}_linux-x86_64.tar.xz";
    hash = "sha256-ZyPF+Wb4Ecox5VVyeRWXs5i9pr5j/XS/pA56POF+MBk=";
  };

  dontPatchELF = true;
  nativeBuildInputs = [ wrapGAppsHook3 ];

  libPath =
    lib.makeLibraryPath [
      atk
      cairo
      dbus-glib
      gdk-pixbuf
      glib
      gtk3
      libGL
      libva
      libx11
      libxcomposite
      libxcursor
      libxdamage
      libxext
      libxfixes
      libxi
      libxrandr
      libxtst
      libxcb
      libgbm
      pango
      pciutils
      alsa-lib
      libpulseaudio
    ]
    + ":"
    + lib.makeSearchPathOutput "lib" "lib" [ stdenv.cc.cc ];

  desktopItem = makeDesktopItem {
    name = "zotero";
    exec = "zotero -url %U";
    icon = "zotero";
    comment = finalAttrs.meta.description;
    desktopName = "Zotero";
    genericName = "Reference Management";
    categories = [
      "Office"
      "Database"
    ];
    startupNotify = true;
    mimeTypes = [
      "x-scheme-handler/zotero"
      "text/plain"
    ];
  };

  installPhase = ''
    runHook preInstall

    dir=$out/lib/zotero-${finalAttrs.version}
    mkdir -p "$dir" $out/bin
    cp -r * "$dir"
    ln -s "$dir/zotero" $out/bin/zotero

    install -Dm444 ${finalAttrs.desktopItem}/share/applications/* -t $out/share/applications
    for size in 32 64 128; do
      if [ -e icons/icon''${size}.png ]; then
        install -Dm444 icons/icon''${size}.png \
          $out/share/icons/hicolor/''${size}x''${size}/apps/zotero.png
      fi
    done
    if [ -e icons/symbolic.svg ]; then
      install -Dm444 icons/symbolic.svg \
        $out/share/icons/hicolor/symbolic/apps/zotero-symbolic.svg
    fi

    runHook postInstall
  '';

  postFixup = ''
    dir=$out/lib/zotero-${finalAttrs.version}
    for executable in zotero-bin plugin-container updater vaapitest minidump-analyzer glxtest; do
      if [ -e "$dir/$executable" ]; then
        patchelf --interpreter "$(cat $NIX_CC/nix-support/dynamic-linker)" "$dir/$executable"
      fi
    done
    while IFS= read -r -d "" f; do
      if isELF "$f"; then patchelf --set-rpath "$libPath" "$f"; fi
    done < <(find "$dir" -type f -print0)
  '';

  meta = {
    homepage = "https://www.zotero.org";
    description = "Collect, organize, cite, and share your research sources (beta channel)";
    mainProgram = "zotero";
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
    license = lib.licenses.agpl3Only;
    platforms = [ "x86_64-linux" ];
  };
})
