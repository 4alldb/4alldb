# Tutorial — 4alldb passo a passo pelo console

Guia prático para usar o 4alldb do zero pelo terminal. Cada passo é verificável: o resultado esperado aparece junto ao comando. Detalhes completos da linguagem em `docs/guide/4ql-reference.md`, operação/administração em `docs/guide/operations.md`, guia para agentes de IA em `docs/guide/agents.md`.

## O que é

Um registro do 4alldb carrega quatro coisas ao mesmo tempo:

- **D** — documento JSON estruturado,
- **V** — vetores de busca semântica (gerados da NOTE pelo modelo embutido),
- **G** — grafo de propriedades escrito em Cypher,
- **B** — arquivo binário opcional de qualquer tamanho.

Tudo é consultado por uma linguagem só, a **4QL**, pela porta **16180**.

---

## Passo 1 — instalar

```bash
sudo ./scripts/install.sh
```

Ferramentas instaladas: `/usr/local/bin/4alldbd` (servidor) e `/usr/local/bin/4alldb` (cliente). Configuração em `/etc/4alldb/4alldbd.toml`; credenciais do primeiro start em `/etc/4alldb/4alldbd.env` (somente root). Sem instalar, rode a partir do repositório: `cargo build --release` e use `target/release/4alldbd` e `target/release/4alldb`.

Alternativa de desenvolvimento (sem systemd): rode o servidor na pasta de dados atual e o cliente apontando para ele.

```bash
4alldbd --data-dir /tmp/4alldb-dev &
4alldb -c "STATS"
```

## Passo 2 — conectar (shell interativo)

```bash
4alldb
```

O shell usa as variáveis de ambiente abaixo (todas opcionais; o servidor local padrão é `127.0.0.1:16180`):

| Variável | Para quê |
|---|---|
| `FOURALLDB_HOST` / `FOURALLDB_PORT` | endereço do servidor |
| `FOURALLDB_USER` | usuário (padrão `root`) |
| `FOURALLDB_PASSWORD` / `FOURALLDB_TOKEN` | senha ou token de acesso |

Exemplo:

```bash
export FOURALLDB_HOST=127.0.0.1 FOURALLDB_PORT=16180 FOURALLDB_USER=root
export FOURALLDB_PASSWORD=$(sudo cat /etc/4alldb/4alldbd.env | grep PASSWORD | cut -d= -f2)
4alldb
```

## Passo 3 — criar uma coleção

```sql
CREATE COLLECTION books;
```

Resultado: `Coleção books criada.` Confirme: `SHOW COLLECTIONS;` lista `books`. Idioma das mensagens: `SET LANGUAGE 'pt-BR';` (ou inicie com `4alldb --lang pt-BR`).

## Passo 4 — inserir registros (D + V + G)

```sql
INSERT INTO books
  DOC {"title": "Dune", "year": 1965, "tags": ["sci-fi"]}
  NOTE "Novela de ficção sobre política, religião e ecologia em um planeta deserto."
  GRAPH $$
    SET self:Book
    MERGE (a:Author {name: 'Frank Herbert'})
    CREATE (self)-[:WRITTEN_BY]->(a)
  $$;
```

- `DOC` é o documento JSON (chaves de topo com `_` são reservadas do 4alldb).
- `NOTE` é texto livre — gera os vetores de busca semântica.
- `GRAPH` é Cypher entre `$$...$$`; `self` é o nó do próprio registro.

Confirme: `GET FROM books ID '<ulid-retornado>' VERBOSITY full;` mostra documento, nota, grafo e binário. Guarde o ULID — ele é usado nos próximos passos.

## Passo 5 — inserir com binário

Prepare um arquivo (ex.: `cover.jpg`) e anexe com `BINARY STREAM`:

```sql
INSERT INTO books
  DOC {"title": "Dune", "year": 1965}
  NOTE "Capa do livro."
  GRAPH "SET self:Book"
  BINARY STREAM 'cover.jpg' COMPRESSION fast;
```

O 4alldb fatia o arquivo (FastCDC), comprime (zstd), deduplica por BLAKE3 e **extrai metadados automaticamente** para `DOC._binary`. Veja: `GET FROM books ID '<ulid>' VERBOSITY full;` — aparecem `name`, `size`, `media_type`, `hash`, `chunks` em `_binary`.

## Passo 6 — buscar por documento, nota e grafo

```sql
FIND IN books WHERE DOC.year < 1970 AND NOTE NEAR "planeta deserto" MIN SCORE 0.4
  RETURN DOC.title, SCORE
  ORDER BY SCORE DESC LIMIT 10;
```

- `DOC.campo` filtra pelo JSON (use ponto para campos aninhados, ex.: `DOC.autor.nome`).
- `NOTE NEAR "texto"` busca semântica; `SCORE` volta preenchido só quando há NEAR.
- Sem filtros `DOC`/`NOTE`/`GRAPH`, `FIND IN books;` lista tudo (coleção inteira).

Filtros extras: `CONTAINS`, `IN [v1, v2]`, `EXISTS`, `NOT`, `OR`. Detalhes e exemplos: `HELP FIND;` dentro do shell.

## Passo 7 — buscas nos metadados e no grafo (espaço único)

Consulte qualquer parte do banco sem escrevar JOINs:

```sql
FIND COLLECTIONS;                             -- catálogo de coleções
FIND BINARIES WHERE media_type = 'image/jpeg' RETURN hash, size, name;
FIND NODES WHERE p.name = 'Frank Herbert' RETURN labels, owner;
FIND RELATIONSHIPS WHERE type = 'WRITTEN_BY';
FIND PASSAGES WHERE record = '<ulid>';
FIND CHUNKS;                                  -- somente leitura
```

Campos de filtro e retorno por tipo: ver a tabela em `docs/guide/4ql-reference.md`. Uma coleção chamada `binaries` continua acessível por `FIND IN binaries;` — a palavra é contextual, não reservada.

## Passo 8 — grafo direto com GRAPH WRITE

O `GRAPH WRITE` cria e apaga elementos do grafo **fora de um registro** (elementos "livres"):

```sql
-- 1. Simulação (dry run): sem EXPECT, nada é gravado
GRAPH WRITE $$CREATE (t:Tag {name: 'sci-fi'})$$;

-- 2. Aplicação: EXPECT declara a contagem esperada (INV-15)
GRAPH WRITE $$CREATE (t:Tag {name: 'sci-fi'})$$ EXPECT 1;

-- 3. Consultar e ligar a um registro
CYPHER $$MATCH (t:Tag {name: 'sci-fi'}) RETURN t.name$$;
```

Regras de segurança (INV-16):

- âncoras `Record` e rótulos/tipos reservados (`Binary`, `MediaType`, `HAS_BINARY`, `OF_TYPE`) nunca são alvo — erro `GRF-FORBIDDEN`, mesmo com `FORCE`;
- elemento de outro registro ou legado exige `FORCE` + papel admin — erro `4QL-GRAPH-OWNERSHIP`;
- elementos **livres** sobrevivem ao GC e à exclusão do registro que os referenciou.

## Passo 9 — atualizar e apagar (EXPECT obrigatório em massa)

Toda escrita em massa exige `EXPECT <contagem>`; sem `EXPECT` é **simulação** (nada muda):

```sql
UPDATE books WHERE DOC.title = 'Dune' SET DOC.year = 1966;        -- simulação
UPDATE books WHERE DOC.title = 'Dune' SET DOC.year = 1966 EXPECT 1;
UPDATE * WHERE DOC.year > 1900 SET DOC.revisado = true EXPECT 2;  -- multi-coleção
DELETE FROM books WHERE DOC.year < 1900;                          -- simulação
DELETE FROM books WHERE DOC.year < 1900 EXPECT 1;
DELETE FROM books ALL EXPECT 5;                                   -- apaga tudo que casar
```

Confira a simulação no campo `dry_run` do resultado (`4alldb --json`). Erros úteis: `4QL-EXPECT-MISMATCH` (contagem divergente, nada gravado), `4QL-UNSAFE-DELETE` (sem WHERE/ID/ALL).

## Passo 10 — índices, planos e diagnóstico

```sql
CREATE INDEX ON books (year);      -- acelera DOC.year
EXPLAIN FIND IN books WHERE DOC.year = 1965;  -- plano real (índice usado)
DESCRIBE books;                    -- campos encontrados, índices, amostra
STATS;                             -- contadores: records, nodes, chunks, free_nodes...
HELP FIND;                         -- sintaxe e exemplo de cada comando
```

## Passo 11 — baixar o binário

```sql
FETCH BINARY FROM books ID '<ulid>' TO 'saida.jpg';
FETCH BINARY FROM books ID '<ulid>' RANGE 0..1048576 TO 'parte.jpg';
```

## Passo 12 — one-shot para scripts e agentes

```bash
4alldb -c "FIND IN books WHERE DOC.year = 1965 RETURN DOC.title"           # texto
4alldb --json -c "FIND IN * RETURN DOC.title, COLLECTION"                  # JSON
```

Mesmo conteúdo nos dois formatos. Com `--json`, simulações aparecem em `extra.dry_run` e o plano do `EXPLAIN` em `plan`. Códigos de erro estáveis (`4QL-SYNTAX-001`, `4QL-EXPECT-MISMATCH`, `GRF-FORBIDDEN`…) permitem automatizar por código, não por texto.

## Passo 13 — serviço systemd

```bash
sudo systemctl start 4alldbd && sudo systemctl enable 4alldbd
systemctl status 4alldbd
journalctl -u 4alldbd -f
```

Porta ocupada? O erro indica como mudar (`--port` no TOML, prioridade: TOML > flags > ambiente `FOURALLDB_<CHAVE>`).

## Solução de problemas rápidos

| Sintoma | Causa e saída |
|---|---|
| `4QL-EXPECT-MISMATCH` | a contagem real divergiu do EXPECT; nada foi gravado — ajuste e repita |
| `4QL-UNSAFE-DELETE` | DELETE sem WHERE/ID/ALL; adicione filtro ou `ALL` |
| `GRF-FORBIDDEN` | alvo é âncora ou rótulo reservado; não é contornável |
| `4QL-GRAPH-OWNERSHIP` | elemento é de outro registro; `FORCE` + admin |
| `AUTH-FORBIDDEN` | papel insuficiente; use usuário admin para FORCE |
| porta ocupada no start | mudar `--port` no TOML (erro indica a configuração) |

Próximos passos: benchmarks em `docs/benchmarks.md`; referência completa da 4QL em `docs/guide/4ql-reference.md`; operação, backup e restore em `docs/guide/operations.md`.
