# Kuronuri bitmaps

Pixel data extracted from [Kuronuri](https://github.com/lihbr/kuronuri) v0.0.3, used under the
SIL Open Font License 1.1 (see `OFL.txt`). Limited to the characters in `is_wanted` in
`tools/bake-font`, which wrote these files. From `tools/bake-font`:

```sh
cargo run --release -- Kuronuri20-Regular.ttf 20 -5 43 ../../assets/kuronuri/kuronuri-20.bin NotoSerifSC-subset.ttf radicals-20.txt
cargo run --release -- Kuronuri35-Regular.ttf 35 -3 25 ../../assets/kuronuri/kuronuri-35.bin NotoSerifSC-subset.ttf radicals-35.txt
cargo run --release -- Kuronuri50-Regular.ttf 50 -2 18 ../../assets/kuronuri/kuronuri-50.bin NotoSerifSC-subset.ttf radicals-50.txt
cargo run --release -- Kuronuri70-Regular.ttf 70 -2 12 ../../assets/kuronuri/kuronuri-70.bin NotoSerifSC-subset.ttf radicals-70.txt
```

Kuronuri lacks some WaniKani radicals (㑒㦮丆业兑堇龷龸龹𠃌). Those are rasterized from Noto Serif SC
(Copyright 2012 Google Inc., 2017-2024 Adobe), also under the SIL Open Font License 1.1. The subset of
it in `tools/bake-font` has just these characters, and is from Google Fonts.

Other radicals have no character at all. Their drawings are in `tools/bake-font/radicals-*.txt`, which
can be edited by hand. They are made of strokes rasterized from Noto Serif JP (Copyright 2012
Google Inc., 2017-2024 Adobe) and Noto Serif SC, under the same license, except that the
inside of psychopath and its smaller sizes are drawn by hand.
