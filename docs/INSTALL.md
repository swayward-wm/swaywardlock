# Installing swaywardlock

`swaywardlock` is a Linux Wayland screen locker. Prebuilt packages are
published for Debian/Ubuntu (APT), Arch Linux (Pacman), Fedora (Copr), Nix,
and GitHub Releases.

## Debian / Ubuntu (APT)

Signed APT repository (Ubuntu 24.04+, `amd64`; Debian 13 is untested):

```sh
curl -fsSL https://martintrojer.github.io/apt/martintrojer.gpg \
  | sudo tee /usr/share/keyrings/martintrojer.gpg >/dev/null

cat <<'EOF' | sudo tee /etc/apt/sources.list.d/martintrojer.sources >/dev/null
Types: deb
URIs: https://martintrojer.github.io/apt
Suites: stable
Components: main
Signed-By: /usr/share/keyrings/martintrojer.gpg
EOF

sudo apt update
sudo apt install swaywardlock
```

## Arch Linux (Pacman)

Signed Pacman repository (works natively with `pacman`, `paru`, and `yay`):

```sh
curl -fsSL https://martintrojer.github.io/arch/martintrojer.asc | sudo pacman-key --add -
sudo pacman-key --lsign-key 93E2ECB818B105C553936FE2D588210C663CD427

cat <<'EOF' | sudo tee -a /etc/pacman.conf >/dev/null

[martintrojer]
Server = https://martintrojer.github.io/arch/$arch
EOF

sudo pacman -Syu swaywardlock
```

## Fedora (Copr)

```sh
sudo dnf copr enable martintrojer/swaywardlock
sudo dnf install swaywardlock
```

## Nix / NixOS

Install from the flake:

```sh
nix profile install github:swayward-wm/swaywardlock
```

**This does not install a PAM service.** Without `/etc/pam.d/swaywardlock`, swaywardlock still
locks but refuses every password. On NixOS use the module below; on other distributions set up
PAM first, see [Nix](USING.md#nix) and [Manual PAM setup](USING.md#manual-pam-setup) in USING.md.

Or add `github:swayward-wm/swaywardlock` as a flake input and enable
`nixosModules.default` (which also wires PAM).

## GitHub Releases

Prebuilt `.deb`, `.rpm`, `.pkg.tar.zst`, and Ubuntu tarballs (with `.sha256`
checksums) are attached to every release on the
[Releases page](https://github.com/swayward-wm/swaywardlock/releases).

## From source

```sh
git clone https://github.com/swayward-wm/swaywardlock.git
cd swaywardlock
cargo build --release --locked
```

See [USING.md](USING.md) for PAM setup, fingerprint auth, and configuration.
