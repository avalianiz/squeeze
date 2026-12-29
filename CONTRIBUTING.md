# Contributing to Squeeze

Issues and pull requests are open. Bug reports and small, focused fixes are the most useful contributions. For a change to behavior, encoding, or the installer, open an issue before you start so it can be scoped before anyone reviews code.

## Reporting bugs and requesting features

Use the issue templates. A report that includes the OS, the Squeeze version, and what the input file was (container, length, resolution — not the file itself) can be reproduced without a long back-and-forth.

## Developing

Requirements: Node.js LTS, Rust, and the [Tauri prerequisites](https://tauri.app/start/prerequisites/) for your OS.

```bash
git clone https://github.com/avalianiz/squeeze.git
cd squeeze
npm install
npm run setup:ffmpeg
npm run tauri dev
```

`npm run setup:ffmpeg` downloads the prebuilt FFmpeg sidecars from the release named in `scripts/ffmpeg/sidecars.lock` and checks their sha256. To build the Linux or Windows sidecars from source instead, run `npm run setup:ffmpeg -- --build` (Windows needs Git Bash and Docker Desktop) or `bash scripts/ffmpeg/docker-build.sh`. A local production build is `npm run tauri build`.

Before you push a `v*` release tag, run:

```bash
npm run preflight
```

That typechecks the frontend and checks `NOTICES.txt`. The tag must match the version in `package.json`, `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml`, or the release stops.

Do not commit `src-tauri/binaries/`, installer artifacts, `.env` files, or anything under `.keys/`. The updater private key stays in GitHub secrets.

## Dependencies and notices

Third-party licenses are listed in `NOTICES.txt`. That file is generated. After you change `package-lock.json`, `src-tauri/Cargo.lock`, or `scripts/ffmpeg/versions.env`, run:

```bash
npm run notices
```

Commit the updated `NOTICES.txt` with the lockfile change.

## Builds on GitHub

- Pull requests run the typecheck, frontend build, notices check and Rust tests.
- App installers are built only when a `v*` tag is pushed (or when the Release workflow is run by hand from that tag).
- FFmpeg sidecars are built only when someone runs the Build FFmpeg sidecars workflow by hand. Run it when `scripts/ffmpeg/` changes. It tests every build on its own OS before it publishes an `ffmpeg-sidecars-*` release. Then run `scripts/ffmpeg/lock-sidecars.sh <tag>` and commit `scripts/ffmpeg/sidecars.lock`: app builds, CI and `npm run setup:ffmpeg` only use the locked release. A release stops if the locked sidecars lack a component that `scripts/ffmpeg/configure-flags.sh` asks for.

Don't push a `v*` tag to try a build. If it builds, it goes out to everyone.

## License

Your contributions are licensed under the MIT License that covers Squeeze's own code. The bundled FFmpeg and x264 binaries remain under the GPL, with dav1d, zlib and zimg under their own licenses. See `LICENSE` and `NOTICES.txt`.
