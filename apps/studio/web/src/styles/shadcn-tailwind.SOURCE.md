# shadcn Tailwind stylesheet

`shadcn-tailwind.css` is the unchanged `dist/tailwind.css` from the existing
`shadcn` 4.21.1 dependency. Foundry imports only this stylesheet; its checked-in
components do not need the shadcn CLI at build or runtime.

- Source: [published shadcn 4.21.1 archive](https://registry.npmjs.org/shadcn/-/shadcn-4.21.1.tgz), `package/dist/tailwind.css`
- SHA-256: `4c371f7a1ff5d219ae2f7ff28bd256b4346fd546fe46fbae22092e57db2f0fae`
- License: MIT; the original package notice is retained in `shadcn-LICENSE.md`.

Preserve these bytes when updating dependency tooling. A deliberate upstream
stylesheet update requires a new source version and digest plus UI verification.
