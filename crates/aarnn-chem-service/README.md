# aarnn-chem-service

Runs one chemistry world (`crates/aarnn-chem`) on several workers. The
coordinator splits the world's grid into tiles and gives each to a worker. The
result has the same bits as the whole grid in one process.

```bash
cargo build --release -p aarnn-chem-service
target/release/chem-worker --listen 127.0.0.1:47401          # one per worker
target/release/chem-coordinator --world world.json --worker 127.0.0.1:47401 --tiles 2,1,1
target/release/chem-bench --workers 1,2,3,4 --frames 40      # compares every split with the whole grid
```

`world.json` is an `aarnn_chem::scenery::WorldSpec`. A simulator advances the
world with `Gate` and reads concentrations with `Query`
(`proto/chemistry.proto`).

## Limits

- **No authentication and no encryption.** Both programs listen on loopback by
  default. Do not expose them beyond a trusted network.
- **Tried on one machine only**, with worker processes on loopback.
- **More workers help only in larger worlds.** On one laptop, 2 workers ran a
  chamber of 32,560 active cells at 1.2 times the speed of one process and
  4 workers at 0.8 times. With 259,828 active cells, 2 workers reached 1.5 to
  1.7 times. The laptop was throttling, so these figures are rough.
- Tiles are placed again only when a worker joins or is lost, not as load
  changes.
- Tiles exchange their edges through the coordinator, not directly.
- A coordinator that crashes leaves its tiles in the workers' memory until they
  restart. One that is stopped normally releases them.
