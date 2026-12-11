# Dev shell for hacking on llm-toolkit:  nix-shell   (or: nix develop -f shell.nix)
# The system build uses package.nix; this is only for cargo/clippy/rustfmt.
{ pkgs ? import <nixpkgs> { } }:
pkgs.mkShell {
  packages = with pkgs; [ cargo rustc clippy rustfmt rust-analyzer poppler-utils ];
}
