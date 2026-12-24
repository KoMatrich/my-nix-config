# Game dev tools shared by all projects. The Godot editors are in godot.nix;
# Blender, GIMP and Inkscape are general-purpose and stay in home.nix.
{ config, pkgs, ... }:
{
  home-manager.users.${config.local.user} = {
    home.packages = [
      # Text-driven audio: sounds are built from source files, so they can be
      # tweaked and re-rendered.
      pkgs.csound # ambience and pads (.csd)
      pkgs.abcmidi # ABC notation -> MIDI (abc2midi)
      pkgs.fluidsynth # MIDI -> WAV, using the soundfont below
      pkgs.sox # trim, fade, normalize, inspect
    ];

    # Stable path for fluidsynth: ~/.local/share/soundfonts/FluidR3_GM2-2.sf2
    xdg.dataFile."soundfonts/FluidR3_GM2-2.sf2".source =
      "${pkgs.soundfont-fluid}/share/soundfonts/FluidR3_GM2-2.sf2";
  };
}
