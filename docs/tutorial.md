# Tutorial — 4allDB do zero ao uso real

Guia prático em português para usar o 4allDB pelo terminal, do primeiro registro até ingestão de arquivos, descoberta de padrões e evidência verificável. Cada passo é verificável. Referências completas em [README.pt-BR.md](../README.pt-BR.md), [guia para agentes](guide/agents.md) e [referência 4QL](guide/4ql-reference.md).

## O que é

Um **registro** do 4allDB guarda quatro coisas juntas, de forma atômica:

- **D** — documento JSON estruturado, sem schema;
- **V** — uma **nota** em texto livre; o 4allDB gera os vetores com o modelo de embedding embutido (CPU, offline, `potion-multilingual-latin-i8`, 256 dimensões);
- **G** — grafo de propriedades escrito em Cypher, ancorado em `self`;
- **B** — arquivo binário opcional de qualquer tamanho, em stream, com deduplicação e metadados automáticos.

Tudo é consultado por uma linguagem só, a **4QL**, pela porta **16180** (TCP) ou pela API HTTP opcional.

---

## Passo 1 — instalar e iniciar

Instalação no sistema (systemd; requer Linux x86_64/aarch64, Rust 1.100+ e compilador C):

```bash
sudo scripts/install.sh
```

Isso instala `/usr/local/bin/4alldbd` (servidor) e `/usr/local/bin/4alldb` (cliente), a configuração `/etc/4alldb.conf`, a unidade `/etc/systemd/system/4alldbd.service` e a senha inicial em `/etc/4alldb/4alldbd.env` (somente root).

Para desenvolvimento, sem instalar:

```bash
cargo build --release
FOURALLDB_ADMIN_PASSWORD='uma-senha-forte-qualquer' target/release/4alldbd --data-dir ./data &
```

O servidor escuta em `127.0.0.1:16180` por padrão. No primeiro start, `FOURALLDB_ADMIN_PASSWORD` define a senha da conta `admin`; depois disso a variável é ignorada.

## Passo 2 — conectar

```bash
export FOURALLDB_PASSWORD='uma-senha-forte-qualquer'
target/release/4alldb --user admin
```

Variáveis de ambiente úteis:

| Variável | Para quê |
|---|---|
| `FOURALLDB_HOST` / `FOURALLDB_PORT` | endereço do servidor (padrão `127.0.0.1:16180`) |
| `FOURALLDB_USER` | usuário (`admin` na edição community) |
| `FOURALLDB_PASSWORD` | senha |
| `FOURALLDB_TOKEN` | token de API (alternativa à senha) |

No shell interativo, `\?` lista os comandos (`\l`, `\d [coleção]`, `\c [coleção]`, `\x`, `\json`, `\text`, `\lang pt-BR`, `\timing`, `\conninfo`, `\v`). Ctrl-C cancela uma consulta em execução sem derrubar a conexão. Para scripts e agentes, use o modo de execução única: `4alldb --user admin --json -c "..."` (códigos de saída 0 ok, 1 erro de statement, 2 erro de conexão/uso).

## Passo 3 — criar uma coleção e inserir D + V + G

```sql
CREATE COLLECTION books;
```

```sql
INSERT INTO books
  DOC {"title": "Dune", "year": 1965, "tags": ["sci-fi"]}
  NOTE "Romance de ficção científica sobre política, religião e ecologia num planeta deserto."
  GRAPH $$
    SET self:Book, self.title = 'Dune'
    MERGE (a:Author {name: 'Frank Herbert'})
    CREATE (self)-[:WRITTEN_BY]->(a)
  $$;
```

- `DOC` é o objeto JSON. Chaves de topo iniciadas por `_` são reservadas do 4allDB.
- `NOTE` é o texto livre que gera as passagens e vetores.
- `GRAPH` é Cypher entre `$$...$$`; `self` é o nó-âncora do registro (obrigatório referenciar `self`). Sem `GRAPH`, um grafo gerado é criado automaticamente.
- O ID retornado é um **UUIDv7** (36 caracteres, ordenado no tempo).

Confirme com `GET FROM books ID '<uuid-v7>' VERBOSITY full;` — aparecem documento, nota, grafo e metadados.

## Passo 4 — inserir com binário e ver os metadados automáticos

Prepare um arquivo qualquer (por exemplo, `cover.jpg`) e anexe:

```sql
INSERT INTO books
  DOC {"title": "Dune", "year": 1965}
  NOTE "Capa do livro."
  GRAPH "SET self:Book"
  BINARY STREAM 'cover.jpg' COMPRESSION fast;
```

O 4allDB fatia o arquivo em chunks (FastCDC 1/4/16 MiB), verifica BLAKE3, comprime com zstd, deduplica por chunk e **extrai metadados automaticamente**:

- em `DOC._binary`: `name`, `size`, `hash`, `media_type`, `stored_size`, `compression`, `ratio`, `chunks`, `uploaded`, `warnings`; para imagens, `width/height` e EXIF; PDFs, `pages/title/author`; áudio, duração e tags; ZIP/TAR, entradas;
- em V: uma frase automática por idioma (`en-US`, `pt-BR`);
- em G: `(self)-[:HAS_BINARY]->(:Binary)-[:OF_TYPE]->(:MediaType)`.

Inspecione:

```sql
GET FROM books ID '<uuid-v7>' VERBOSITY full;
FIND BINARIES WHERE media_type = 'image/jpeg' RETURN name, size, media_type ORDER BY size DESC;
FETCH BINARY FROM books ID '<uuid-v7>' RANGE 0..1048575 TO 'parte.jpg';
```

O download por faixa lê apenas os chunks necessários. Um binário corrompido é detectado pelo hash na leitura.

## Passo 5 — buscar por documento, nota, grafo e binário

```sql
FIND IN books
  WHERE DOC.year < 1970
    AND DOC.tags CONTAINS 'sci-fi'
    AND NOTE NEAR "política e ecologia num planeta deserto" MIN SCORE 0.2
    AND GRAPH MATCH (self)-[:WRITTEN_BY]->(:Author {name: 'Frank Herbert'})
  RETURN DOC.title, SCORE, BINARY.size
  ORDER BY SCORE DESC
  LIMIT 10;
```

- `DOC.caminho` atravessa arrays (`autor.nome` casa qualquer elemento) e aceita `= != < <= > >=`, `IN [...]`, `CONTAINS`, `EXISTS`, `NOT/AND/OR`.
- `NOTE NEAR` é **híbrido** por padrão (cosseno + escore lexical). Use `USING LEXICAL` para nomes/códigos exatos e `USING VECTOR` para significado puro. `MIN SCORE` corta resultados fracos; `TOP k` escolhe os melhores antes do `LIMIT`.
- `GRAPH MATCH` restringe pelo grafo (`self` é o registro candidato). Caminhos variáveis têm teto de saltos (padrão 10).
- `EXPLAIN FIND ...` mostra o plano (índice x varredura); `FIND INDEXES` lista índices; crie índices com `CREATE INDEX ON books (year);`.

Para consultar o grafo diretamente:

```sql
CYPHER $$ MATCH (b:Book)-[:WRITTEN_BY]->(a:Author) RETURN a.name, count(b) AS total ORDER BY total DESC $$;
```

## Passo 6 — índices, diagnóstico e sessão

```sql
CREATE INDEX ON books (year);
EXPLAIN FIND IN books WHERE DOC.year = 1965;
SHOW COLLECTIONS;
DESCRIBE books;      -- campos observados, contagens, índices e amostra
STATS;               -- records, vetores, nós, chunks, bytes, consultas, modelo
HELP FIND;           -- sintaxe e exemplo de cada comando
```

Idioma das mensagens: `SET LANGUAGE 'pt-BR';` ou `4alldb --lang pt-BR`. Palavras-chave, códigos de erro, campos JSON e rótulos de grafo nunca mudam com o idioma.

## Passo 7 — atualizar, apagar e escrita em massa com segurança

```sql
-- Simulação: em UMA coleção, UPDATE/DELETE com WHERE/ID aplicam de imediato.
-- Use EXPECT para conferir a contagem dentro do lock e abortar tudo se divergir.
UPDATE books WHERE DOC.year < 1900 SET DOC.archived = true EXPECT 2;
DELETE FROM books WHERE DOC.year < 1900 EXPECT 1;

-- Escrita multi-coleção: sem EXPECT é simulação (nada é gravado)
UPDATE * WHERE DOC.archived = true SET DOC.hidden = true;
UPDATE * WHERE DOC.archived = true SET DOC.hidden = true EXPECT 12;

-- Concorrência otimista
UPDATE books ID '<uuid-v7>' IF VERSION 1 SET DOC.rating = 5;
```

- `UPDATE`/`DELETE` sem `ID`, `WHERE` ou `ALL` falham (`4QL-UNSAFE-UPDATE`/`4QL-UNSAFE-DELETE`).
- `EXPECT n` divergente → `4QL-EXPECT-MISMATCH`, nada é gravado. `MAX n` limita linhas afetadas (`4QL-MAX-AFFECTED`).
- `IF VERSION` desatualizado → `REC-VERSION-CONFLICT`; releia com `GET` e repita.
- Escritas multi-coleção/massa emitem linha de auditoria (sem os valores).
- Elementos do grafo criados por um registro pertencem a ele; outros registros podem referenciar, não alterar (`4QL-GRAPH-OWNERSHIP`). `GRAPH WRITE` cria/edita elementos livres: sem `EXPECT` é simulação.

## Passo 8 — buscar dentro de arquivos (ingestão + citação)

```bash
4alldb --user admin ingest ~/manuais --collection manuais --dry-run   # inspeciona sem gravar
4alldb --user admin ingest ~/manuais --collection manuais            # PDF, TXT, MD: um registro por página
4alldb --user admin search manuais "como pedir férias"               # mostra arquivo:página, score e trecho
```

- PDF, TXT e MD viram **um registro por página** com `DOC.source.{name,path,hash}`, `DOC.page`, `DOC.pages`, `DOC.records`; a nota é o texto da página; o binário original fica anexado ao primeiro registro. Outros arquivos viram um registro com o binário.
- Idempotente pelo hash BLAKE3: repetir só carrega o que mudou; carga interrompida é completada; arquivo alterado no mesmo caminho substitui o antigo.
- `--ocr` lê páginas digitalizadas com `pdftoppm` + `tesseract`; `--no-binary` não envia o original; `--quiet` silencia o progresso.
- `search --mode hybrid|lexical|vector` — use `lexical` para nomes e identificadores.

Busca combinada nos arquivos ingeridos:

```sql
FIND IN manuais
  WHERE DOC.source.name = 'manual.pdf'
    AND NOTE NEAR "férias" MIN SCORE 0.2
  RETURN DOC.page, SCORE, NOTE
  ORDER BY SCORE DESC LIMIT 5;
```

## Passo 9 — descoberta de padrões e relações

```sql
DISCOVER ON books KIND entity;        -- campos que repetem e podem virar nós
DISCOVER ON books KIND dependency;    -- A -> B em >= 99% dos registros
DISCOVER ON books KIND community TOP 10;
DISCOVER ON books KIND duplicate;     -- binários quase iguais (MinHash)
RELATED TO books ID '<uuid-v7>' TOP 5;
```

- Cada linha traz `kind`, `subject`, `score`, `support`, `state`, `method`, `method_version`, `as_of` e explicação em `en-US`/`pt-BR`.
- A descoberta é estatística e determinística, **sem LLM e sem rede**; não grava nos registros, no grafo do usuário nem na evidência.
- `WITH DERIVED` usa a camada derivada (cache reconstruível) só durante a consulta; `SHOW GRAPH RULES`, `DERIVE STATUS`, `DERIVE REBUILD` controlam regras.
- Campos com aparência de credencial são protegidos: `MARK SECRET`, `UNMARK SECRET`, `SHOW SECRETS` (nunca mostram valores).

## Passo 10 — evidência verificável

```sql
EVIDENCE STATUS;      -- tree_size, checkpoints, chave pública (extra.evidence.public_key)
PROVE RECORD FROM books ID '<uuid-v7>' WITH PAYLOAD;
PROVE FIND IN books WHERE DOC.year = 1965 LIMIT 5;
PROVE ABSENCE RECORD FROM books ID '<uuid-v7>';
```

Cada escrita/atualização/exclusão acrescenta uma folha ao log de Merkle append-only, na mesma transação. Checkpoints são assinados com ML-DSA-65 (pós-quântico). O bundle retornado em `extra.evidence` é verificado **offline**:

```bash
4alldb --json -c "EVIDENCE STATUS" > status.json
# guarde extra.evidence.public_key em public_key.txt
4alldb --json -c "PROVE RECORD FROM books ID '<uuid-v7>' WITH PAYLOAD" > reply.json
# extraia extra.evidence de reply.json para bundle.json
4alldb verify bundle.json --key public_key.txt
```

A evidência prova existência/ausência do conteúdo registrado, não que o conteúdo seja verdadeiro nem cobre o que foi escrito com evidência desligada. Vetores e camada derivada ficam fora do hash do registro.

## Passo 11 — API HTTP para agentes

Habilite a porta em `/etc/4alldb.conf` (ou `--config`):

```toml
http_port = 16181
```

Crie um token (o segredo aparece uma única vez) e chame a API:

```bash
4alldb --user admin -c "CREATE TOKEN FOR admin"
curl -sS -H "Authorization: Bearer $FOURALLDB_TOKEN" http://127.0.0.1:16181/v1/server
curl -sS -H "Authorization: Bearer $FOURALLDB_TOKEN" -H 'Content-Type: application/json' \
  -d '{"text":"FIND IN books WHERE NOTE NEAR $q RETURN DOC.title, SCORE LIMIT 5","params":{"q":"planeta deserto"}}' \
  http://127.0.0.1:16181/v1/query
```

A API é sem estado, usa a mesma 4QL, o mesmo JSON e os mesmos códigos de erro do TCP. Contrato em [docs/spec/http-api.yaml](spec/http-api.yaml); outras linguagens podem implementar o [protocolo de frames](spec/protocol.md).

## Passo 12 — operação: backup, manutenção e serviço

```sql
STATS;
REINDEX books;                          -- regenera vetores com o modelo atual
COMPACT;                                -- libera chunks sem referência
BACKUP TO '/var/backups/4alldb/2026-12-17';
```

```bash
# restauração offline (servidor parado)
sudo systemctl stop 4alldbd
sudo -u 4alldb 4alldbd restore --from /var/backups/4alldb/2026-12-17 --data-dir /var/lib/4alldb
sudo systemctl start 4alldbd
```

- O restore confere BLAKE3 de cada arquivo e as contagens contra `MANIFEST.json`.
- `EXPORT TO 'dir'` / `IMPORT FROM 'dir'` movem dados entre versões/instalações.
- TLS remoto obrigatório: configure `bind`, `tls_cert`, `tls_key` e use `4alldb --host ... --tls --ca ca.pem`; a troca de chaves é híbrida pós-quântica `X25519MLKEM768` com fallback X25519.
- `journalctl -u 4alldbd -f` mostra logs estruturados; `SHOW SLOW` lista consultas lentas (admin).

## Solução de problemas rápidos

| Sintoma | Causa e saída |
|---|---|
| `4QL-EXPECT-MISMATCH` | a contagem real divergiu do `EXPECT`; nada foi gravado — ajuste e repita |
| `4QL-UNSAFE-DELETE` / `4QL-UNSAFE-UPDATE` | falta `ID`/`WHERE`/`ALL`; adicione alvo |
| `4QL-EXPECT-MISMATCH` em multi-coleção | sem `EXPECT` era simulação; veja `extra.dry_run` e reenvie com `EXPECT n` |
| `GRF-FORBIDDEN` | alvo é âncora ou rótulo/tipo reservado (`Record`, `Binary`, `MediaType`, `HAS_BINARY`, `OF_TYPE`); `FORCE` não contorna |
| `4QL-GRAPH-OWNERSHIP` | elemento pertence a outro registro; referencie em vez de alterar |
| `VEC-STALE-MODEL` | vetores de modelo antigo; rode `REINDEX` (admin) |
| `REC-NOT-FOUND` | não é erro: `counts.returned = 0` com aviso; confira o ID |
| `AUTH-FORBIDDEN` | papel insuficiente; na community, operações administrativas exigem `admin` |
| porta ocupada no start | erro nomeia a porta e a configuração; ajuste `port` em `/etc/4alldb.conf` |
| `SRV-FORMAT-OLDER` | diretório de formato antigo; exporte com a versão antiga e importe num diretório novo |

Próximos passos: [README.pt-BR.md](../README.pt-BR.md), [guia para agentes](guide/agents.md), [referência 4QL](guide/4ql-reference.md), [operações](guide/operations.md), [benchmarks](benchmarks.md).
