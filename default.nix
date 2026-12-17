{ pkgs ? import <nixpkgs> {}
, lib ? pkgs.lib
}:

pkgs.rustPlatform.buildRustPackage {
  pname = "fart";
  version = "2.0.0";

  src = lib.cleanSource ./.;

  cargoLock = {
    lockFile = ./Cargo.lock;
  };

  meta = with lib; {
    description = "Find And Replace Text command line utility";
    homepage = "https://github.com/lionello/fart-it";
    license = licenses.gpl2Plus;
    mainProgram = "fart";
  };
}
