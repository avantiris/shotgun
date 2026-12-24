# Decisions

Choices between real alternatives that no spec or spike covers. Newest first.

## Release build (2026-12-24)

Releases up to 0.5.0 took 11 to 43 minutes on GitHub, nearly all of it in
`nix build .#appimage`, and the file was 1.06 GB.

- **The AppImage has its own, smaller tools** (`portableTools` in
  `flake.nix`). `ffmpeg-full` brings 1.6 GB along; the headless ffmpeg brings
  0.3 GB and lacks only the `rubberband` filter, which is switched on.
  `gifski` is built without its video reader (it had an ffmpeg 6 of its own;
  the export gives it frames through a pipe), and `git` without Perl and
  Python. A new ffmpeg filter or encoder in the code has to be in the
  headless build too. The Nix package keeps `ffmpeg-full`, which the public
  cache has ready built.
- **Dependencies are compiled apart from the program**
  (`cargoDependenciesWith`), from the workspace's manifests with empty
  crates at version 0.0.0. So neither a change to the program nor the
  version number of a release compiles them again. Rejected: crane, one more
  flake input for about sixty lines, and it does not leave out the version.
- **The Actions cache keeps `release-inputs`**, as a Nix binary cache in a
  folder. Only what no public cache has is made there. Rejected: a hosted
  cache (an account and a secret), and caching all of `/nix` (gigabytes, and
  mostly what cache.nixos.org has). A scheduled run touches the cache, since
  GitHub drops one after seven days without use.
- **The AppImage's starter is patched** (`appRun` in `flake.nix`): the one of
  nix-appimage only worked where a `/nix/store` exists. Drop the patch when
  upstream has it (the build then fails at `--replace-fail`).
- **The asset's name has no version**, so that the website can link to the
  newest file without a script.

## Website on GitHub Pages (2026-12-24)

Plain HTML and CSS in `site/`, published by a workflow. There is one page
and nothing to generate, so no site generator. Pages is where the
organisation's other project sites are.
