{
  description = "FART, the Find And Replace Text command line utility";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs = { nixpkgs, ... }: {
    packages = nixpkgs.lib.genAttrs [
      "aarch64-darwin"
      "aarch64-linux"
      "x86_64-linux"
    ] (system: {
      default = import ./default.nix { pkgs = nixpkgs.legacyPackages.${system}; };
    });
  };
}
