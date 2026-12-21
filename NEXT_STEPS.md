# Next steps

The TUI is a prototype/experimental frontend (a web frontend may follow eventually), so these steps prioritize proving interactions over production polish.
The card review loop already exists as an example app: English front, transliteration back, grade with 1-4, Space/Enter for the next card, `?` asks a question about the current card in an iMessage-style reply bubble, Esc exits to chat, and `/` opens a deck picker.

## 1. AI provider streaming

Status: done (prototype).

- Shipped a `StreamingBubble` kind plus `MessageContent::Streaming{text, active}` that is appended token by token; text renders italic while active, with no cursor.
- `ChatHistory` messages now carry a stable `MessageId` (u64), and streaming appends/finishes by id.
- The streaming example holds `ActiveStream{id, mpsc rx, pending VecDeque<UiEvent>}` and drains the pending queue on disconnect; `fail_streaming(id, error)` in `ChatHistory` posts an Info bubble below the failed stream.
- Provider slices A+B: async-openai + futures, with a producer thread running a current_thread tokio runtime that forwards delta.content over an mpsc channel.
- keys.env is loaded at startup (searching cwd ancestors, real env wins) for `OPENCODE_API_KEY`; a missing key or provider error posts an Info bubble instead of crashing.
- Provider defaults corrected after a live 400 diagnosis: base `https://opencode.ai/inference/go/openai/v1` (Go-scoped key; the balance variant is `/inference/openai/v1`), model `glm-5.3`, the `x-opencode-session` header required, and provider errors truncated to 600 chars.
- Standalone `examples/streaming` (TUI) and `examples/provider_check` (non-TUI; exit 2 on missing key, exit 1 on provider error) are both live-verified.

## 2. Live database

Status: next.

- Engine: Postgres via the workspace `srs_db` crate (tokio-postgres); `DbSession::connect(database_url)` is async NoTls with no pool; `DATABASE_URL` is required with no default; Flyway V1 lives at `flyway/migrations/V1__initial.sql`.
- Schema: decks/cards/reviews; cards has `due_at TIMESTAMPTZ` default now plus `idx_cards_due_at`/`idx_cards_deck_due`; reviews.rating is SMALLINT 1..4 (1 Again .. 4 Easy, matching the UI keys 1-4); the `apply_review_push` SQL plus `DbSession::push_review(ReviewInput)` already exist.
- Known gap to fix first: `apply_review_push` never updates due_at/state (`V1__initial.sql:274-285`), so a new migration/function update is needed that sets `due_at = reviewed_at + interval` and state — otherwise graded cards stay immediately due; adjacent note: `rust/db/src/main.rs:42` prints `DATABASE_URL` in migrate-status, redact before live use.
- Missing `srs_db` queries to add: next-due-card (deck_id + `due_at <= NOW()` ORDER BY due_at LIMIT 1, returning front/back — the current `CardRow`/`get_card` omits front/back), deck progress counts (due remaining + MIN(due_at)), and list decks (for the picker).
- Temp DB lifecycle in the card_review example: create a temp database per run on the local Postgres, apply the V1 DDL, seed the dummy Tamil deck via `create_deck`/`create_card` (12 cards, English front/translit back, currently `build_tamil_deck` card_review/main.rs:67-91), and drop the database on exit (guard cleanup on quit/panic paths); the async connect must happen before the sync build_app/run loop (tokio runtime setup like the streaming producer).
- Example wiring seams: replace the deck_pos cycling in `push_next_card` (card_review/main.rs:119-127) with the next-due query; `grade_current` (:129) also calls `push_review` with a Rating-to-i16 mapping alongside `grade_current_card`; the deck picker (DECK_NAME const :43, pick_deck :155) lists DB decks and sets deck_id for queries; `Card.id` is String <- `Uuid::to_string`, and front/back TEXT -> `Text::from`.
- Progress bubble: a new Bubble kind/MessageContent variant — deck done -> time until the next review from MIN(due_at), otherwise a one-line remaining summary; the trigger point (on empty queue/start/after last grade) to confirm during its slice.
- Suggested slice order: (2a) due_at migration fix + `srs_db` due/progress/list queries + tests, (2b) temp-DB lifecycle + seeding in card_review replacing the in-memory deck, (2c) grade writes the review row, (2d) progress bubble.

## 3. JSON-like edit API for the AI provider

Status: not started.

- Provide a text-based, JSON-like API for the AI provider to suggest edits to the deck, for example `{"add_deck": {"name": "My New Deck", "description": "..."}}`.
- Suggested edits should map directly to SQL queries; `add_deck` maps to the existing `DbSession::create_deck` once §2 lands.
- The user should explicitly approve *all* database updates; no AI-suggested edit is applied without approval.

## Decisions

- AI provider: OpenAI via the `async-openai` Rust library, with the API key read from the environment or keys.env (env wins); defaults after live diagnosis: base `https://opencode.ai/inference/go/openai/v1` (Go-scoped key; balance variant `/inference/openai/v1`), model `glm-5.3`, `x-opencode-session` header required.
- Streaming bubble: a new dedicated `StreamingBubble` kind whose state is appended token by token, leaving `ChatBubble` for complete text.
- Database: reuse the workspace `srs_db` crate, seeding a temporary instance per run and cleaning it up on exit.
- Approval UX: dedicated Approve/Reject keys on the edit-proposal bubble, shown in a guide bar.
- Sequence: streaming prototype done, live database next, JSON-like edit API last.
