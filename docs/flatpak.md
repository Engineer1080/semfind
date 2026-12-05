# Semfind on Flatpak

The first Flatpak target is the GTK app and its bundled Semfind CLI. The app
should start on a system without the Debian package. Keep the existing app ID
`io.github.engineer1080.semfind` and use the Flatpak-specific XDG directories
for models, settings, and the index.

## Application behavior

- Index folders granted through the file chooser. Inside Flatpak, the GUI
  offers folder selection and leaves out the full home scan. The indexer
  accepts granted document portal paths and continues to skip hidden files,
  symlinks, and unrelated runtime paths.
- Granite 97M on CPU is the first-run baseline. Semfind finds an installed
  Granite checkpoint in `share/semfind/model/granite-97m-r2` relative to the
  application prefix when the default checkpoint is absent from the user data
  directory. An explicit or saved model choice takes precedence. An empty
  profile can index folders offline when both checkpoint files are bundled.
  Packages should ship the pinned ONNX and tokenizer files and include their
  applicable license notices. If the checkpoint is absent, the model picker
  still offers a hash-verified download.
- Keep filename search for images, video, and audio. The sandboxed GUI leaves
  out Florence-2 and EmbeddingGemma 2 setup, which currently installs a
  user-local PyTorch runtime.
- The built-in command and settings catalogs are available after indexing.
  Searching host applications, discovering host Manpages and settings, opening
  host settings panels, and GPU inference need separate integration tests.

## Release preparation

The [desktop entry](../packaging/deb/io.github.engineer1080.semfind.desktop),
[AppStream metadata](../packaging/deb/io.github.engineer1080.semfind.metainfo.xml)
and [icons](../packaging/deb/icons) are the upstream starting points. The existing
desktop entry uses the Debian launch path. The Flatpak build needs a command
that resolves to its own bundled GUI.

Before submitting, choose a tagged release and verify that the build works from
source with locked Rust dependencies and the required Python runtime
dependencies. AppStream includes the upstream release history and links the
[demo screenshot](screenshots/semfind-search.png) to a pinned Git commit.
Capture an updated screenshot from the release build when its interface or
version changes. Run the Flathub linter on the final app metadata and build.
See the [submission process](https://docs.flathub.org/docs/for-app-authors/submission)
and [metadata guidelines](https://docs.flathub.org/docs/for-app-authors/metainfo-guidelines).

Use an empty Flatpak profile to test model setup, folder selection, indexing,
opening a result, and searching with the network disconnected after setup.
Restart the app to test persistent folder access, then verify that revoking a
grant removes access to its search results. Also test PDF extraction using the
bundled `pdftotext` and coexistence with a separate native Semfind install.

Flathub requires the maintainer to author the manifest without AI assistance
and handle the submission and review manually. Disclose the affected parts and
approximate extent of known AI-generated material in the upstream project or
packaging. See the [generative AI policy](https://docs.flathub.org/docs/for-app-authors/requirements#generative-ai-policy).
