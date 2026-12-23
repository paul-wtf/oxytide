{ lib, rustPlatform }:

rustPlatform.buildRustPackage {
  pname = "oxytide-jam-server";
  version = (lib.importTOML ../jam-server/Cargo.toml).package.version;
  src = import ./source.nix { inherit lib; };
  cargoLock.lockFile = ../Cargo.lock;

  cargoBuildFlags = [
    "--package"
    "jam-server"
  ];
  cargoTestFlags = [
    "--package"
    "jam-server"
    "--package"
    "jam-proto"
  ];

  meta = {
    description = "Relay server for Oxytide jams";
    homepage = "https://github.com/wildesPepega/oxytide";
    license = lib.licenses.gpl3Only;
    mainProgram = "oxytide-jam-server";
    platforms = lib.platforms.unix;
  };
}
