# Test fonts

`SpaceGrotesk-Digits.ttf` is a subset of [Space Grotesk](https://github.com/floriankarsten/space-grotesk) v2.000 (SIL Open Font License 1.1, see `OFL.txt`):
the variable font instanced at `wght=400` and cut down to the digits `0`–`9` and the `tnum` feature with fontTools.
Its default digits are proportional, so tests can check that `tnum` makes them tabular.

`NotoSansDevanagari-Mixed.ttf` is a subset of [Noto Sans Devanagari](https://github.com/notofonts/devanagari) v2.007 Regular (SIL Open Font License 1.1, see `NotoSansDevanagari-OFL.txt`):
cut down with fontTools to the characters of `ACIPSU ()0123456789 से दृश्य में ब्लेंड करें क्षि कॉपी`, with all their OpenType features and without hinting.
It covers both Latin and Devanagari, so tests can check that each is shaped as its own script.
