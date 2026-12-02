# Status

What works, and how it was checked (laravel-rust 0.1.4, Laravel 13, PHP 8.4).

| Area | State | Checked with |
|---|---|---|
| `analyze` | works | blog fixture: 2 migrations, 5 models, 3 FormRequests, 10 routes |
| Migration translation | works for Blueprint chains; data statements (`DB::...`) become TODOs | unit test + both fixtures compile |
| Model generation | columns from replayed migrations + casts, hidden → `#[serde(skip)]`, BelongsTo/HasOne/HasMany/BelongsToMany | fixtures compile; chirps and blog JSON matches PHP |
| FormRequest → input | rules in declaration order, fill structs match column nullability (`Sometimes<T>` for optional non-null columns) | blog `POST api/posts` valid + invalid match PHP byte for byte (after normalization) |
| Front door | unported routes forward to PHP (method, path, query, headers, body, status, headers) | chirps 4/4, blog 19/19 recordings match with every route forwarded |
| `record` | generated cases (valid/invalid/missing/pagination) + user cases; DB changes per request | both fixtures |
| `gate` | status, content type, location, JSON/HTML body, DB changes; timestamps, local origins, CSRF tokens normalized; `ignore` paths | unit test + fixtures |
| `port` loop | prompt → agent → build → stub check → full gate → feedback, N rounds | chirps with a scripted agent (`tests/agents/chirps-agent.sh`) that fails round 1 and fixes from feedback; chirps 2/2 routes native and passing |
| Real AI agent | not yet run | no agent CLI/API key on the dev VM |

Known differences the gate catches that the generator doesn't solve: `BelongsToMany` pivot attributes (`tags[*].pivot`) aren't serialized by Laravel for Rust; framework 404/405 messages differ (ignored by default).
