# cryoglyph 0.1.0, patched for Hitch

A copy of cryoglyph 0.1.0 from crates.io (iced's GPU text renderer, a fork of glyphon;
MIT OR Apache-2.0 OR Zlib, see the LICENSE files), used through `[patch.crates-io]`.

One change, in `src/text_atlas.rs` (`InnerAtlas::grow`): when the glyph atlas grows, the old
texture is copied into the new one on the GPU (submitted at once) instead of every cached glyph
being rasterized again into its old slot. A glyph rasterized again can come out a different
size than its slot and overwrite its neighbours, which showed other glyphs in place of letters.
The atlas textures get `COPY_SRC` for the copy. Same approach as
https://github.com/MarinPostma/cryoglyph/pull/1.

Drop this copy when iced ships a cryoglyph with the fix.
