# Runtime CRUD benchmark results (raw run)

Run: 2026-12-21T10:19:37+00:00  
Relora commit (working tree may differ): `ba87c4b`  
Postgres: 16.16 (Ubuntu 16.16-0ubuntu0.24.04.1) (settings: {"autovacuum": "on", "fsync": "on", "max_connections": "100", "shared_buffers": "128MB", "synchronous_commit": "on", "work_mem": "4MB"})  
Machine: Intel(R) Xeon(R) Platinum 8321HC CPU @ 1.40GHz, 4 CPUs visible, 7998 MiB RAM, linux/x86_64 (shared VM; see README caveats)  
Versions (Cargo.lock): relora 0.1.0, sea-orm 2.0.4, diesel 2.4.1, diesel-async 0.10.1, sqlx 0.9.1, tokio 1.55.0, bb8 0.9.1  
Rounds: 5, pool max/min 5/1, seed 10000 users / 1000 posts, quick smoke run: False

| Operation | Library | Median (us) | Round medians min-max (us) | Spread | p95 pooled (us) | ops/sec |
|---|---|---:|---:|---:|---:|---:|
| insert_single | relora | 294.8 | 284.3-330.4 | 15.6% | 537.3 | 3392 |
| insert_single | sea-orm | 308.7 | 263.5-322.9 | 19.2% | 503.8 | 3239 |
| insert_single | diesel-async | 566.7 | 534.1-633.8 | 17.6% | 923.0 | 1765 |
| insert_single | sqlx | 272.2 | 249.5-312.7 | 23.2% | 474.7 | 3674 |
| find_by_pk | relora | 193.5 | 186.0-239.9 | 27.9% | 326.3 | 5167 |
| find_by_pk | sea-orm | 215.1 | 198.5-260.2 | 28.7% | 346.3 | 4648 |
| find_by_pk | diesel-async | 213.7 | 200.5-241.9 | 19.4% | 346.8 | 4680 |
| find_by_pk | sqlx | 170.0 | 165.5-199.6 | 20.0% | 276.2 | 5883 |
| filtered_list_limit_100 | relora | 775.0 | 758.9-810.7 | 6.7% | 1083.6 | 1290 |
| filtered_list_limit_100 | sea-orm | 692.3 | 675.8-787.1 | 16.1% | 1008.3 | 1444 |
| filtered_list_limit_100 | diesel-async | 566.9 | 556.8-603.2 | 8.2% | 867.1 | 1764 |
| filtered_list_limit_100 | sqlx | 665.5 | 630.4-727.2 | 14.5% | 918.0 | 1503 |
| update_by_pk | relora | 334.6 | 309.7-362.4 | 15.7% | 490.9 | 2989 |
| update_by_pk | sea-orm | 339.6 | 315.6-407.5 | 27.1% | 550.4 | 2945 |
| update_by_pk | diesel-async | 628.1 | 615.9-642.0 | 4.2% | 944.5 | 1592 |
| update_by_pk | sqlx | 304.4 | 291.5-354.3 | 20.6% | 499.5 | 3285 |
| bulk_insert_1000 | relora | 20042.2 | 19887.4-21824.1 | 9.7% | 28208.6 | 50 |
| bulk_insert_1000 | sea-orm | 19331.5 | 18862.9-19593.6 | 3.8% | 29807.1 | 52 |
| bulk_insert_1000 | diesel-async | 20082.0 | 19754.3-20503.0 | 3.7% | 30652.5 | 50 |
| bulk_insert_1000 | sqlx | 17583.8 | 17187.7-19717.3 | 14.4% | 26879.1 | 57 |
| eager_load_100_users_x_10_posts | relora | 5730.6 | 5690.5-6015.4 | 5.7% | 7444.9 | 175 |
| eager_load_100_users_x_10_posts | sea-orm | 4718.2 | 4564.3-5070.8 | 10.7% | 6912.3 | 212 |
| eager_load_100_users_x_10_posts | diesel-async | 2919.5 | 2884.6-3097.9 | 7.3% | 4256.2 | 343 |
| eager_load_100_users_x_10_posts | sqlx | 3462.2 | 3412.7-3531.4 | 3.4% | 4382.3 | 289 |
| aggregate_count | relora | 1596.7 | 1584.7-1621.2 | 2.3% | 2030.4 | 626 |
| aggregate_count | sea-orm | 1627.9 | 1599.2-1888.2 | 17.8% | 2899.8 | 614 |
| aggregate_count | diesel-async | 1605.3 | 1524.6-1668.9 | 9.0% | 2414.8 | 623 |
| aggregate_count | sqlx | 1619.2 | 1602.1-1638.6 | 2.3% | 2102.9 | 618 |

Median = median of per-round medians. ops/sec = 1e6 / median us (for bulk_insert_1000 this is batches/sec; rows/sec is 1000x). Every block was checksum- and row-count-verified across libraries (see verifications in raw.json). Methodology and caveats: ../README.md.
