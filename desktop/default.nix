# Desktop environment: GNOME only (Hyprland was removed).
# GDM, autologin, xkb layout and other desktop-agnostic settings stay in
# configuration.nix.
{
  imports = [
    ./gnome.nix
  ];
}
