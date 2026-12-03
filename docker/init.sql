CREATE TABLE IF NOT EXISTS users (
    id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY,
    username VARCHAR(64) NOT NULL UNIQUE,
    email VARCHAR(191) NOT NULL UNIQUE,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    metadata JSON NULL,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS projects (
    id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY,
    owner_id BIGINT UNSIGNED NOT NULL,
    name VARCHAR(120) NOT NULL,
    budget DECIMAL(12, 2) NOT NULL DEFAULT 0.00,
    created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT fk_projects_owner FOREIGN KEY (owner_id) REFERENCES users(id)
);

INSERT IGNORE INTO users (username, email, is_active, metadata) VALUES
    ('alice', 'alice@querydeck.dev', TRUE, '{"role":"admin","team":"core"}'),
    ('bob', 'bob@querydeck.dev', TRUE, '{"role":"dev","team":"ui"}'),
    ('charlie', 'charlie@querydeck.dev', FALSE, NULL);

INSERT IGNORE INTO projects (owner_id, name, budget) VALUES
    (1, 'QueryDeck Core', 15000.00),
    (2, 'QueryDeck Svelte UI', 12500.50),
    (1, 'MariaDB Benchmarks', 4200.00);
