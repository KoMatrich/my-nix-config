# Electronics: KiCad for schematics/PCBs, plus the STM8 toolchain
# (SDCC compiler, stm8flash) and ST-Link USB access for flashing.
{ pkgs, ... }:
{
  environment.systemPackages = [
    pkgs.kicad # full build incl. 3D models; kicad-small drops them if space matters
    pkgs.sdcc # C compiler for STM8 (sdcc -mstm8)
    pkgs.stm8flash # flash STM8 over ST-Link V2 (SWIM)
    pkgs.stlink # st-info / st-flash for STM32, ships the ST-Link udev rules
    pkgs.gnumake # the firmware and schematic Makefiles
  ];

  # Lets the user open the ST-Link without sudo.
  services.udev.packages = [ pkgs.stlink ];
}
