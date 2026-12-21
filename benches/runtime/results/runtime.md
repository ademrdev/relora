# Runtime CRUD benchmark results (raw run)

Run: 2026-12-21T12:28:37+00:00  
Relora commit (working tree may differ): `5c9c264`  
Postgres: 16.16 (Ubuntu 16.16-0ubuntu0.24.04.1) (settings: {"autovacuum": "on", "fsync": "on", "max_connections": "100", "shared_buffers": "128MB", "synchronous_commit": "on", "work_mem": "4MB"})  
Machine: AMD EPYC 9D25 126-Core Processor, 4 CPUs visible, 7997 MiB RAM, linux/x86_64 (shared VM; see README caveats)  
Versions (Cargo.lock): relora 0.1.0, sea-orm 2.0.4, diesel 2.4.1, diesel-async 0.10.1, sqlx 0.9.1, tokio 1.55.0, bb8 0.9.1  
Rounds: 11, pool max/min 5/1, seed 10000 users / 1000 posts, quick smoke run: False

| Operation | Library | Median (us) | Round medians min-max (us) | Spread | p95 pooled (us) | ops/sec |
|---|---|---:|---:|---:|---:|---:|
| insert_single | relora | 135.6 | 101.6-738.3 | 469.5% | 3605.3 | 7375 |
| insert_single | sea-orm | 148.9 | 102.7-258.7 | 104.8% | 3647.3 | 6716 |
| insert_single | diesel-async | 296.3 | 184.3-493.7 | 104.4% | 6002.4 | 3375 |
| insert_single | sqlx | 130.9 | 97.3-209.8 | 85.9% | 3072.6 | 7638 |
| find_by_pk | relora | 91.8 | 76.2-136.8 | 66.1% | 2995.7 | 10898 |
| find_by_pk | sea-orm | 97.2 | 66.4-128.0 | 63.4% | 2810.4 | 10287 |
| find_by_pk | diesel-async | 87.0 | 61.7-93.7 | 36.8% | 3174.0 | 11490 |
| find_by_pk | sqlx | 87.8 | 75.1-136.0 | 69.3% | 3249.3 | 11389 |
| filtered_list_limit_100 | relora | 446.6 | 262.3-1505.2 | 278.3% | 4092.4 | 2239 |
| filtered_list_limit_100 | sea-orm | 333.1 | 253.2-1955.3 | 511.0% | 4724.4 | 3002 |
| filtered_list_limit_100 | diesel-async | 326.8 | 198.1-416.0 | 66.7% | 4001.3 | 3060 |
| filtered_list_limit_100 | sqlx | 365.0 | 243.7-1342.5 | 301.0% | 4055.5 | 2740 |
| update_by_pk | relora | 139.0 | 113.8-279.6 | 119.3% | 3782.3 | 7193 |
| update_by_pk | sea-orm | 168.9 | 127.8-242.8 | 68.1% | 3870.6 | 5919 |
| update_by_pk | diesel-async | 322.8 | 188.5-420.9 | 72.0% | 5981.2 | 3098 |
| update_by_pk | sqlx | 136.4 | 111.9-199.7 | 64.4% | 3687.4 | 7331 |
| bulk_insert_1000 | relora | 11578.3 | 9992.5-74396.3 | 556.2% | 82552.8 | 86 |
| bulk_insert_1000 | sea-orm | 10141.1 | 8667.0-78796.2 | 691.5% | 82718.4 | 99 |
| bulk_insert_1000 | diesel-async | 11535.9 | 10219.7-47034.9 | 319.1% | 78197.3 | 87 |
| bulk_insert_1000 | sqlx | 9380.5 | 8388.3-33993.3 | 273.0% | 78742.2 | 107 |
| eager_load_100_users_x_10_posts | relora | 5190.6 | 2543.8-6212.7 | 70.7% | 69100.4 | 193 |
| eager_load_100_users_x_10_posts | sea-orm | 4918.3 | 2953.8-6569.2 | 73.5% | 68617.7 | 203 |
| eager_load_100_users_x_10_posts | diesel-async | 3830.5 | 1730.8-4994.8 | 85.2% | 65061.1 | 261 |
| eager_load_100_users_x_10_posts | sqlx | 4683.9 | 3964.3-5989.6 | 43.2% | 67611.9 | 213 |
| aggregate_count | relora | 1130.7 | 769.4-1664.5 | 79.2% | 7693.3 | 884 |
| aggregate_count | sea-orm | 1653.8 | 903.5-2116.0 | 73.3% | 22358.1 | 605 |
| aggregate_count | diesel-async | 1013.1 | 694.1-1694.0 | 98.7% | 7051.4 | 987 |
| aggregate_count | sqlx | 1258.5 | 1111.0-2005.7 | 71.1% | 14990.6 | 795 |

Median = median of per-round medians. ops/sec = 1e6 / median us (for bulk_insert_1000 this is batches/sec; rows/sec is 1000x). Every block was checksum- and row-count-verified across libraries (see verifications in raw.json). Methodology and caveats: ../README.md.
