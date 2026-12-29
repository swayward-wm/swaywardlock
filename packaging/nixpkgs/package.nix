{
  # core functions
  lib,
  fetchFromGitHub,
  rustPlatform,

  # nativeBuildInputs
  installShellFiles,
  pkg-config,
  scdoc,

  # nativeBuildInputs and buildInputs
  python3,

  # buildInputs
  cairo,
  libGL,
  libxkbcommon,
  pam,
  pango,
  wayland,

  # nativeInstallCheckInputs
  versionCheckHook,

  # passthru
  nix-update-script,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "swaywardlock";
  version = "26.12.0";

  src = fetchFromGitHub {
    owner = "swayward-wm";
    repo = "swaywardlock";
    tag = "swaywardlock-v${finalAttrs.version}";
    hash = "sha256-JXYpodyGVN46wgAR8hjwM30QcTwy5et847KwIL1ZqyA=";
  };

  cargoHash = "sha256-n13Ios6b/NFRItmooVkqpxE4Md3lL+EGL4DrYgQU/qg=";

  __structuredAttrs = true;
  strictDeps = true;

  postPatch = ''
    patchShebangs contrib/swaylock-to-kdl contrib/hyprlock-to-kdl
  '';

  nativeBuildInputs = [
    installShellFiles
    pkg-config
    python3
    scdoc
  ];

  buildInputs = [
    cairo
    libGL
    libxkbcommon
    pam
    pango
    python3
    wayland
  ];

  # Keep the package on real PAM, never the test-auth feature.
  buildNoDefaultFeatures = true;
  buildFeatures = [ ];

  postInstall = ''
    installShellCompletion --cmd swaywardlock \
      --bash <($out/bin/swaywardlock completions bash) \
      --fish <($out/bin/swaywardlock completions fish) \
      --zsh <($out/bin/swaywardlock completions zsh)
    scdoc < docs/swaywardlock.1.scd > swaywardlock.1
    installManPage swaywardlock.1
    install -Dm755 contrib/swaylock-to-kdl $out/bin/swaywardlock-swaylock-to-kdl
    install -Dm755 contrib/hyprlock-to-kdl $out/bin/swaywardlock-hyprlock-to-kdl
    mkdir -p $out/share/doc/swaywardlock
    cp -r docs examples pam $out/share/doc/swaywardlock/
    install -m644 README.md LICENSE $out/share/doc/swaywardlock/
    python3 contrib/check-doc-kdl $out/bin/swaywardlock
    for example in examples/*.kdl; do
      $out/bin/swaywardlock validate -c "$example"
    done
  '';

  env.RUSTFLAGS = toString (
    map (arg: "-C link-arg=" + arg) [
      "-Wl,--push-state,--no-as-needed"
      "-lEGL"
      "-lwayland-client"
      "-lwayland-egl"
      "-Wl,--pop-state"
    ]
  );

  nativeInstallCheckInputs = [ versionCheckHook ];
  versionCheckProgramArg = "-V";
  doInstallCheck = true;

  passthru.updateScript = nix-update-script {
    extraArgs = [
      "--version-regex"
      "swaywardlock-v(.*)"
    ];
  };

  meta = {
    description = "Wayland screen locker for the swayward-wm family";
    homepage = "https://github.com/swayward-wm/swaywardlock";
    changelog = "https://github.com/swayward-wm/swaywardlock/releases/tag/${finalAttrs.src.tag}";
    license = lib.licenses.gpl3Plus;
    maintainers = with lib.maintainers; [ martintrojer ];
    mainProgram = "swaywardlock";
    platforms = lib.platforms.linux;
  };
})
