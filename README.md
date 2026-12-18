# OpenReader

Lector de EPUB gratuito, sin cuentas y sin almacenamiento. Backend en Rust (axum), frontend en Astro.

## Desarrollo

```sh
cd backend && cargo run          # API en http://127.0.0.1:3000
cd frontend && pnpm install && pnpm dev   # web en http://localhost:4321
```

## Producción

```sh
cd frontend && pnpm install && pnpm build
cd ../backend && cargo run --release   # sirve la web y la API
```

Variables: `ADDR` (por defecto `127.0.0.1:3000`) y `DIST_DIR` (por defecto `../frontend/dist`).

## Privacidad

El archivo se procesa en memoria y se descarta. No hay base de datos, disco, registros de
contenido, cookies ni `localStorage`. Si pones un proxy delante, revisa que no guarde en disco
los cuerpos de las peticiones (nginx lo hace por defecto: `client_body_buffer_size`).
