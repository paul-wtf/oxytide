# Releasing

GitHub Actions builds every download from a tag (`.github/workflows/release.yml`).

1. Set the new version in `Cargo.toml`, `jam-proto/Cargo.toml` (and the `jam-proto` dependency in
   `Cargo.toml`) and `jam-server/Cargo.toml`, run `cargo check` so `Cargo.lock` follows, and
   commit.
2. Tag the commit and push the tag:

   ```sh
   git tag v1.4.0
   git push origin v1.4.0
   ```

3. The workflow checks that the tag matches the version, runs the tests, then builds on its own
   machines:

   | File | Built on |
   | --- | --- |
   | `oxytide-linux-x86_64`, `oxytide-x86_64.AppImage` | Ubuntu 24.04 (needs glibc 2.39 or newer) |
   | `oxytide-windows-x86_64.exe` | Ubuntu, cross-compiled with MinGW |
   | `oxytide-macos-universal.zip` | macOS, `scripts/build-macos.sh` |
   | `oxytide-jam-server-*` | Ubuntu, `scripts/build-jam-server.sh` |

   and adds `SHA256SUMS`. About 15 minutes later everything except the macOS app is in a
   **draft** release of the tag. GitHub's macOS runners can keep a job queued for a long time, so
   the release doesn't wait for them: the zip and its line in `SHA256SUMS` are added once the
   macOS job is done.
   If no runner takes the job, GitHub cancels it after about 15 minutes ("The job was not
   acquired by Runner"). *Re-run failed jobs* on the run's page tries again, and the zip still
   goes into the same release.
4. Write the release notes in the draft and publish it once `oxytide-macos-universal.zip` is
   there. Until you publish it nobody sees it, and the apps' update check ignores it.

If a release for the tag already exists when you push it, the workflow adds the files to it
instead of making a draft. If that release is already published, the files go public as soon as
the builds finish.

Clippy also runs, but its warnings don't stop the release. They show up as annotations on the run.

To build without releasing, start the workflow by hand (*Actions → Release → Run workflow*). The
files are then attached to the run as the artifact `release`, the macOS app separately as
`macos`.

## macOS signing

The macOS app is signed ad hoc, not with an Apple Developer ID, and it is not notarized. People
who download the zip with a browser confirm it once in *System Settings → Privacy & Security*;
`install.sh` and the app's own updates do not trigger that. Notarizing would need a paid Apple
Developer account.
