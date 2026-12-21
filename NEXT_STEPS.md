# Next steps

The TUI is a prototype/experimental frontend (a web frontend may follow eventually), so these steps prioritize proving interactions over production polish.
The card review loop already exists as an example app: English front, transliteration back, grade with 1-4, Space/Enter for the next card, `?` asks a question about the current card in an iMessage-style reply bubble, Esc exits to chat, and `/` opens a deck picker.

## 1. AI provider streaming

- Send queries to an AI provider and stream the response into application state, reflected in the UI in real time.
- Use a library for the AI provider API instead of hand-rolling the wire protocol.
- Build a separate test application to prototype streaming text in the UI.
- Streaming will require an extension to the Bubble pattern, since current bubbles are built from complete text snapshots rather than incrementally appended tokens.

## 2. Live database

- Connect the UI to a live database.
- Add a chat bubble kind that shows progress through decks: if a deck is done, say how long until the next review; otherwise print a one-line summary of what remains to be done.
- Review feedback (grades) should write into the database.
- Choosing the next card to review should be a database query.
- Transfer the dummy Tamil deck into a temporary database that is populated every time the example app starts and cleaned up whenever the example app exits.

## 3. JSON-like edit API for the AI provider

- Provide a text-based, JSON-like API for the AI provider to suggest edits to the deck, for example `{"add_deck": {"name": "My New Deck", "description": "..."}}`.
- Suggested edits should map directly to SQL queries.
- The user should explicitly approve *all* database updates; no AI-suggested edit is applied without approval.

## Decisions

- AI provider: OpenAI via the `async-openai` Rust library, with the API key read from the environment and the model configurable.
- Streaming bubble: a new dedicated `StreamingBubble` kind whose state is appended token by token, leaving `ChatBubble` for complete text.
- Database: reuse the workspace `srs_db` crate, seeding a temporary instance per run and cleaning it up on exit.
- Approval UX: dedicated Approve/Reject keys on the edit-proposal bubble, shown in a guide bar.
- Sequence: streaming prototype first (separate test app), then live database, then the JSON-like edit API.
