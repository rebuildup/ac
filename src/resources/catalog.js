// atc extension module catalog.
//
// Single source of truth for page-assist module metadata: the
// content-script bootstrap (modules.js) and the options page
// (options.js) both read this list. An entry only appears here once
// its behavior file under modules/ ships — the Rust export test keeps
// the manifest, this catalog, and the files on disk consistent.
//
// Entry shape:
//   id               stable identifier, matches modules/<id>.js
//   title            options-page label (Japanese UI)
//   description      one-line explanation shown under the title
//   defaultEnabled   initial state before the user chooses
//                    (permission-requiring modules stay OFF until
//                    explicit opt-in)
//   requiresPermission  informational flag; the options page notes
//                    that the feature asks for extra browser rights
//   urlPrefixes      pathname prefixes where the module may run;
//                    empty means every atcoder.jp page
//   modes            optional exclusive choices, e.g.
//                    [{ id: 'full', label: '…' }, { id: 'minimal', … }]

'use strict';

globalThis.atcCatalog = [];
