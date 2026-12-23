{
  lib,
  stdenv,
  rustPlatform,
}:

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
  # it binds 127.0.0.2 to 127.0.0.4, and macOS has only 127.0.0.1 on its loopback interface
  checkFlags = lib.optionals stdenv.hostPlatform.isDarwin [
    "--skip=probes_from_more_addresses_than_it_keeps_track_of_are_ignored"
  ];

  meta = {
    description = "Relay server for Oxytide jams";
    homepage = "https://github.com/wildesPepega/oxytide";
    license = lib.licenses.gpl3Only;
    mainProgram = "oxytide-jam-server";
    platforms = lib.platforms.unix;
  };
}
