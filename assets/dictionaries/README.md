# The built-in dictionaries

British (`en_GB`, with *-ise*) and American (`en_US`) English, in Hunspell's
format: an `.aff` file of rules and a `.dic` file of words, the second
compressed. `src/spell.rs` puts them in the program.

They are the size 60 Hunspell dictionaries made from SCOWL, version
2020.12.07, as published in UTF-8 by
[wooorm/dictionaries](https://github.com/wooorm/dictionaries) at commit
`8cfea406b505e4d7df52d5a19bce525df98c54ab` (`dictionaries/en-GB` and
`dictionaries/en`). Nothing in them was changed. Their licence, the same for
both, is in [LICENSE-SCOWL](LICENSE-SCOWL).

To put a newer one in: `gzip -9nc index.dic > en_GB.dic.gz`, and copy
`index.aff` to `en_GB.aff`.
