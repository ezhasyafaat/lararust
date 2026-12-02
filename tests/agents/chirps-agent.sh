#!/usr/bin/env bash
# A scripted stand-in for an AI agent, for testing the port loop on the chirps fixture.
# Its first attempt sorts the wrong way; once the prompt carries gate feedback it fixes that.
set -euo pipefail
prompt="$(cat "$LARARUST_PROMPT_FILE")"
order="asc"
if grep -q "Result of your previous attempt" <<<"$prompt"; then order="desc"; fi
cat > src/http/handlers/chirps.rs <<RUST
use laravel::pagination::Paginator;
use laravel::prelude::*;

use crate::models::Chirp;

pub async fn index() -> laravel::Result<Json<Paginator<Chirp>>> {
    let chirps = Chirp::query()
        .with(Chirp::author)
        .order_by(Chirp::id.${order}())
        .paginate(50)
        .await?;

    Ok(Json(chirps))
}

pub async fn show(mut chirp: Chirp) -> laravel::Result<Json<Chirp>> {
    chirp.load(Chirp::author).await?;

    Ok(Json(chirp))
}
RUST
echo "fake agent wrote chirps.rs (order=${order})"
