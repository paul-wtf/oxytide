{ lib }:

lib.fileset.toSource {
  root = ../.;
  fileset = lib.fileset.unions [
    ../Cargo.toml
    ../Cargo.lock
    ../build.rs
    ../src
    ../assets
    ../examples
    ../jam-proto
    ../jam-server
  ];
}
