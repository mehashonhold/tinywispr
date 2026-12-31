# Changes to the vendored tinyasr

## Explicit context phrases: limit 64 -> 256 (`src/context.rs`)

`ContextGraph::from_phrases` used only the first `MAX_PHRASES * 2` (64) phrases and dropped the rest
without saying so, while TinyWispr lets a user save 200 names. Explicit phrases now have their own limit,
`MAX_EXPLICIT_PHRASES = 256`. `MAX_PHRASES` (32), which limits the phrases `from_sources` extracts from
free text, is unchanged. Nothing else differs from upstream.
