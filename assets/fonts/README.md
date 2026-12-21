# Fonts built into the player

All are free under the SIL Open Font License 1.1 (the OFL-*.txt files here; each
font file also carries its copyright and licence notice).

- **Golos Text** (Paratype): the player's default font.
- **Bricolage Grotesque**, **Inter**, **Figtree**, **Manrope**, **Instrument Sans**,
  **Schibsted Grotesk**: from Google Fonts' repository
  (github.com/google/fonts, `ofl/<name>/`), whose files are variable fonts.
  `make-fonts.py` turns each into a plain regular (400) and semi-bold (600) file:
  Bricolage Grotesque at its 14 pt optical size and normal width, Inter at its
  14 pt optical size, Instrument Sans at normal width; letters kept: Latin,
  Greek, Cyrillic, punctuation and common symbols; hinting dropped (the player
  draws text unhinted).

  ```
  pip install fonttools
  python make-fonts.py <folder with the downloaded variable fonts> <output folder>
  ```
