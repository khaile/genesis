# Glossary

Domain language for Genesis. Use these terms in code, reviews, and design notes.

- **Document**: A PDF known to the library, identified by the SHA-256 of its bytes. A document has a title, file name, local path, page count, and optional bucket key.
- **Library**: The collection of documents together with their local files, covers, reading state, bookmarks, and sync journal. The library module is the single owner of document lifecycle, including the sync worker and the object-store adapter.
- **Preferences**: Durable application configuration (bucket connection, interface font and theme, AI assistant model settings), owned by a small handle over the settings table.
- **Reasoning settings**: Whether a reasoning model thinks before answering (`enabled`) and how hard (`effort`: low, medium, or high). The effort is only sent with a request while thinking is enabled.
- **Advanced model settings**: The sampling parameters sent with a model request (temperature, top-p, top-k, presence and repetition penalties). An unset parameter is omitted from the request so the server applies its own default.
- **Explanation**: The model's answer about a selected passage, streamed into a card anchored to the selection.
- **Settings modal**: The preferences editor, shown over the current page (library or reader) so closing it returns to the same reading position.
- **Reading state**: The last page and zoom for a document.
- **Category**: A local label grouping documents in the library. A document can carry several, and a category exists exactly while some document has it. Names compare case-insensitively, and each category keeps a stable color across renames (its hue is stored by name in `category_colors`). Stored in the database only, never synced to the bucket.
- **Bookmark**: A saved page in a document.
- **Highlight**: A colored glyph range on one page, drawn as a filled highlight or an underline, stored with the passage's text. Picking a color that already covers the whole selection removes those highlights. Any other pick recolors only the selected glyphs; the rest of an overlapping highlight stays.
- **Contents**: The PDF outline (table of contents).
- **Cover**: The cached first-page thumbnail for a document.
- **Bucket**: A Hugging Face Storage Bucket that stores PDFs, reached through the S3 protocol or through a local mount of the bucket.
- **Object store**: The bucket operations the library needs (list, head, get, put, copy, delete). It sits behind a seam with the Hugging Face S3 adapter and a local-mount adapter; the tests drive the S3 adapter against an embedded S3-compatible server.
- **Bucket sync journal**: Durable local records of pending renames, pending deletions, and synced object metadata. It lets sync retry safely after failure or quit.
- **Sync worker**: The background worker that retries the sync journal and moves PDFs between the bucket and the library, reporting progress as events.
- **Page tile**: A vertical slice of a rendered page, bounded so one bitmap stays within the memory budget.
- **Page layout**: The computed geometry of a page in the reader: available width from the viewport, sidebar, padding and zoom; display size; tile count and spans; visible tile range.
- **Text flow**: The normalized reading-order stream of a page's glyphs, with the source glyph of every character and the kind of every break. It owns the line and word break rules, so find and copy always agree.
- **Library view**: The library screen's query, category filter, current page, visible slice, and cover cache. Rows open documents by id, never by position in a filtered list.
