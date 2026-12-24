# Status

```
nix develop --command bash scripts/check.sh                       # everything: format, lints, all tests, the website's check
nix develop --command cargo nextest run -p sg-core <part of name>  # one test
bash scripts/check-site.sh                                         # only the website (no Nix needed)
nix build .#appimage                                               # what a release uploads
```

What is built, milestone by milestone: `docs/spec/08-milestones.md`.
Measured budgets: `docs/perf-log.md`. Decisions outside the specs and
spikes: `docs/DECISIONS.md`.

## Website

- `site/` is the whole website: plain HTML and CSS, no build step. Look at
  it with any file server, e.g. `python3 -m http.server -d site`.
- `.github/workflows/website.yml` publishes it to
  <https://avantiris.github.io/shotgun> when `site/` changes on `main`.
  The repository's Pages setting has to be "GitHub Actions"; an owner sets
  that once by hand. Until then the workflow fails.
- `scripts/check-site.sh` holds it to the repository: the file name it
  downloads, the packages it names, its links and its icon.
- `site/editor.png` is a picture of the packaged program (`shot:` step).

## Releases

- `.github/workflows/release.yml`, on every push to `main` with a `feat`,
  `fix` or `perf` commit. The asset is `shotgun-x86_64.AppImage`, without a
  version, so that `releases/latest/download/shotgun-x86_64.AppImage`
  always is the newest. Up to 0.5.0 the name had the version in it.
