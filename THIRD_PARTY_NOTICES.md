# Third-party notices

The [MIT License](LICENSE) covers the project authors’ original code and documentation. It does not grant rights held by third parties.

## DSP tables

The repository contains [DSP constants](native/kern/open/tables.c) and [codebook data](native/kern/open/codebook/codebook_tab.c). Their provenance has not been independently verified. The MIT notice does not establish permission to redistribute any third-party material in those tables.

## Dependencies and tools

- Rust dependencies and build tools retain their own licenses. [Cargo.lock](Cargo.lock) lists the versions used by the kernel.
- FFmpeg and FFprobe are external tools, not included in the kernel source or the desktop ZIP. Their licensing depends on the build you use.
- The desktop release includes `WebView2Loader.dll` and uses the Microsoft Edge WebView2 Runtime. The repository’s MIT license does not cover these Microsoft components.

## Trademarks

DSEE HX, Music Center and other product names belong to their respective owners. This project is independent of Sony and is not endorsed by Sony.
