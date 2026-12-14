# Drosophila BANC robot I/O map (14 December 2026)

Tables behind `docs/research/drosophila-io-map-2026-12-14.md`:

- `outputs_48.csv`: identity of the 48 brain outputs of `network_drosophila_banc.json` in BANC v888.
- `mn_joint_map.csv`: the 21 motor neurons, their muscles, the robot joint they move and the command direction.
- `joint_coverage.csv`: MNs per robot joint, and the outputs the current hash mapping uses.
- `dn_routing.csv`: where each of the 27 descending neurons sends its output (direct and two-hop onto the MNs).
- `sensors_418.csv`: the 418 sensory channels and the neurons they feed today.

Source: BANC v888 (Bates et al. 2026, Nature 656:957-970, doi:10.1038/s41586-026-10735-w;
data doi:10.7910/DVN/7WTH1N), CC BY 4.0. Derived tables, research use.
