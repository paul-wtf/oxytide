{
  lib,
  stdenv,
  rustPlatform,
  pkg-config,
  alsa-lib,
  libGL,
  libxkbcommon,
  wayland,
  libx11,
  libxcursor,
  libxi,
  libxrandr,
  imagemagick,
  libicns,
}:

let
  inherit (stdenv.hostPlatform) isLinux isDarwin;
  version = (lib.importTOML ../Cargo.toml).package.version;
  # winit and the app itself open these with dlopen, so nothing links them
  dlopened = [
    libGL
    libxkbcommon
    wayland
    libx11
    libxcursor
    libxi
    libxrandr
  ];
in
rustPlatform.buildRustPackage {
  pname = "oxytide";
  inherit version;
  src = import ./source.nix { inherit lib; };
  cargoLock.lockFile = ../Cargo.lock;

  cargoBuildFlags = [
    "--package"
    "oxytide"
  ];
  cargoTestFlags = [
    "--package"
    "oxytide"
  ];

  nativeBuildInputs =
    lib.optionals isLinux [ pkg-config ]
    ++ lib.optionals isDarwin [
      imagemagick
      libicns
    ];
  buildInputs = lib.optionals isLinux [ alsa-lib ];

  # the tests reach their local HTTP servers only with debug assertions (src/manifest.rs, src/http.rs)
  checkType = "debug";
  preCheck = ''
    export HOME=$TMPDIR
  '';

  postInstall =
    lib.optionalString isLinux ''
      install -Dm644 assets/oxytide.desktop $out/share/applications/oxytide.desktop
      install -Dm644 assets/icon.png $out/share/icons/hicolor/256x256/apps/oxytide.png
    ''
    + lib.optionalString isDarwin ''
      app=$out/Applications/Oxytide.app/Contents
      mkdir -p $app/MacOS $app/Resources
      mv $out/bin/oxytide $app/MacOS/oxytide
      ln -s ../Applications/Oxytide.app/Contents/MacOS/oxytide $out/bin/oxytide
      substitute assets/macos/Info.plist $app/Info.plist --replace-fail @VERSION@ ${version}
      for size in 16 32 48 128 256; do
        magick assets/icon.png -resize ''${size}x''${size} icon_$size.png
      done
      png2icns $app/Resources/Oxytide.icns icon_*.png
    '';

  postFixup = lib.optionalString isLinux ''
    patchelf --add-rpath ${lib.makeLibraryPath dlopened} $out/bin/oxytide
  '';

  passthru.runtimeLibraries = lib.optionals isLinux dlopened;

  meta = {
    description = "A simple, native TIDAL client";
    homepage = "https://github.com/wildesPepega/oxytide";
    license = lib.licenses.gpl3Only;
    mainProgram = "oxytide";
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
}
