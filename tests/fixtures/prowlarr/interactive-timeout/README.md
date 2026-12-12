# An indexer that does not answer in an interactive search

Hand-made, like every tracker page of the fixtures. Two public Cardigann
definitions, alike but for their site: `prowlarr_interactive_timeout.rs`
(`unarr-core`) and `prowlarr_interactive_through.rs` (`unarr-api`) answer
`quick.test` at once and `stalled.test` only after some seconds (and
a generic Torznab indexer at `torznab.test`, whose capabilities and feed
`prowlarr_interactive_timeout.rs` serves itself, as late), as
TorrentDownload's site did on 12 December 2026 (a `504` after 60 s, then
a `200` in 116 ms on the retry). The tests ask that an interactive search
ends within twice the short timeout and the retry's delay, with the quick
indexer's releases and the stalled one failed; that an automatic search
still waits for it; that a FlareSolverr proxy of the indexer's tags does
not keep the short timeout from its request to the site; and that a
Query Timeout of its own does.

| File | Served for |
|------|------------|
| `unarr-quick.yml` | the definition of the indexer that answers at once (`Definitions/` of the test) |
| `unarr-stalled.yml` | the same at `stalled.test`, whose page the tests serve late |

The page, made by the tests, is a table of `tr.release` rows, each a
`td.title` and a download link.
