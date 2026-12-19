<p align="center">
  <img src="docs/brand/banner.svg" alt="4allDB: um registro para documento, vetores, grafo e binário" width="100%">
</p>

<p align="center">
  <a href="LICENSE"><img alt="Licença: AGPL-3.0-only" src="https://img.shields.io/badge/license-AGPL--3.0--only-00D9FF?labelColor=0F1B3C"></a>
  <img alt="Rust 1.100+" src="https://img.shields.io/badge/rust-1.100%2B-00D9FF?labelColor=0F1B3C&logo=rust">
  <img alt="Linux x86_64 e aarch64" src="https://img.shields.io/badge/linux-x86__64%20%7C%20aarch64-00D9FF?labelColor=0F1B3C&logo=linux&logoColor=white">
  <img alt="Embeddings em CPU, offline" src="https://img.shields.io/badge/embeddings-CPU%20%C2%B7%20offline-00D9FF?labelColor=0F1B3C">
  <img alt="JSON e API HTTP para agentes" src="https://img.shields.io/badge/agents-JSON%20%2B%20HTTP-00D9FF?labelColor=0F1B3C">
  <img alt="Evidência verificável" src="https://img.shields.io/badge/evidence-Merkle%20%2B%20ML--DSA--65-00D9FF?labelColor=0F1B3C">
</p>

<p align="center">
  <a href="#por-que-o-4alldb">Por quê</a> ·
  <a href="#o-modelo-de-registro">Modelo de registro</a> ·
  <a href="#início-rápido">Início rápido</a> ·
  <a href="#recursos">Recursos</a> ·
  <a href="#desempenho-medido">Desempenho</a> ·
  <a href="#documentação">Documentação</a> ·
  <a href="#licença">Licença</a> ·
  <a href="README.md">English</a>
</p>

# 4allDB

**O banco de dados certo para evidência de IA e descoberta de padrões: seu arquivo-fonte, seu significado, suas relações e seus metadados, armazenados em um único registro atômico.**

O 4allDB é um servidor de banco de dados autocontido, de nó único, para engenheiros de IA e desenvolvedores que constroem recuperação aumentada (RAG), GraphRAG, memória de agentes e sistemas de conhecimento auditáveis. Cada **registro** é uma unidade atômica de quatro partes: documento JSON (**D**), nota semântica com vetores internos (**V**), grafo de propriedades (**G**) e um arquivo binário opcional (**B**), todas consultadas por uma única linguagem, a **4QL**, via TCP ou HTTP.

Sem banco vetorial externo. Sem banco de grafos separado. Sem cola para object store. Sem API de embedding. Sem dependência de nuvem.

```sh
curl -fsSL https://4alldb.com/install.sh | sh                    # Linux x86_64 / aarch64, serviço systemd
docker run -d --name 4alldb -e FOURALLDB_ADMIN_PASSWORD='escolha-uma-senha-forte' ghcr.io/4alldb/4alldb
```

<p align="center"><img src="docs/brand/demo.gif" alt="Demonstração do 4allDB: um FIND filtra o documento JSON, busca a nota pelo significado e casa o grafo, com saída em texto e JSON" width="100%"></p>

Se o 4allDB for útil para você, uma ⭐ ajuda outras pessoas a encontrá-lo.

## Por que o 4allDB

| O problema numa stack de IA típica | Como o 4allDB resolve |
|---|---|
| Metadados num banco, embeddings num vector DB, relações num graph DB, arquivos num object store e um pipeline para sincronizar tudo: cada escrita tem vários pontos de falha. | **Um registro, uma escrita atômica.** D, V, G e B são gravados juntos; se qualquer parte falhar, nada é gravado. Um servidor, uma linguagem de consulta, um backup. |
| Embeddings dependem de API externa, custam por token e derivam quando o provedor muda. | **Modelo de embedding multilíngue embutido, em CPU e offline.** Sem rede, sem chaves de API. Os vetores carregam a versão do modelo; `REINDEX` migra e vetores antigos nunca são misturados em silêncio (`VEC-STALE-MODEL`). |
| Respostas de RAG são difíceis de confiar: citações param num ID de chunk e não há como provar o que foi recuperado nem que existia. | **Recuperação com fonte e evidência verificável.** `ingest` preserva nome do arquivo e página; cada escrita acrescenta uma folha a um log de Merkle; checkpoints assinados (ML-DSA-65) e bundles `PROVE` são conferidos offline com `4alldb verify`. |
| Filtros estruturados, busca semântica, travessia de grafo e atributos de arquivo exigem quatro linguagens e middleware. | **Um statement 4QL combina tudo:** filtros `DOC.*`, busca híbrida `NOTE NEAR`, travessia `GRAPH MATCH`, condições `BINARY.*`/`META.*`, com `EXPLAIN` e códigos de erro estáveis. |
| PDFs, imagens, áudio e arquivos compactados entram como blobs opacos; os metadados ficam noutro lugar. | **Camada de binários em stream com metadados automáticos.** Chunks FastCDC, verificação BLAKE3, zstd, deduplicação, leitura por faixa, e metadados extraídos injetados automaticamente em D, V e G. |
| Chamadas de ferramentas por agentes falham com erros de texto inconsistentes e saída não determinística. | **Contrato pronto para agentes:** saída JSON com o mesmo conteúdo do texto, códigos de erro estáveis com linha/coluna/trecho/dica, parâmetros, `HELP`/`DESCRIBE`, consultas canceláveis, API HTTP com contrato OpenAPI e protocolo documentado. |
| Auto-hospedar ou operar em rede isolada significa empilhar vários serviços pesados. | **Um binário autocontido.** 86,5 MiB medidos para o servidor com o modelo de embedding e os parsers (sem dependências além da libc), memória ociosa < 64 MiB, inicialização < 1 s, bind em loopback por padrão, TLS com troca de chaves pós-quântica híbrida. |

## Comparação

Onde o 4allDB se encaixa, e onde alternativas maduras vencem. Com base na documentação pública em dezembro de 2026; correções são bem-vindas em uma issue.

| | 4allDB | PostgreSQL + pgvector + AGE | Qdrant | SurrealDB |
|---|---|---|---|---|
| Documentos JSON, busca vetorial, grafo | ✅ um registro, um comando | ✅ três extensões | vetores + payload | ✅ |
| Embeddings gerados dentro do servidor, offline | ✅ modelo CPU embutido | ❌ externo | ❌ no cliente (FastEmbed) | ❌ externo |
| Linguagem de grafo | subconjunto openCypher | openCypher (AGE) | ❌ | sintaxe própria |
| Arquivos grandes: streaming, deduplicação, leitura por faixa, extração de metadados | ✅ | ❌ | ❌ | parcial |
| Provas de registro/busca/ausência verificáveis offline | ✅ Merkle + ML-DSA-65 | ❌ | ❌ | ❌ |
| Replicação, sharding, alta disponibilidade | ❌ nó único | ✅ | ✅ | ✅ |
| Maturidade e ecossistema | pré-1.0, novo | décadas | maduro | maduro |

## Integrações

- **[Servidor MCP](https://github.com/4alldb/4alldb_mcp)** (stdio e Streamable HTTP) para Claude, Cursor e outros clientes MCP.
- **[Nós comunitários do n8n](https://github.com/4alldb/n8n-nodes-4alldb)**: documentos, busca semântica, grafo e arquivos em workflows.
- API HTTP com [contrato OpenAPI](docs/spec/http-api.yaml) e a crate Rust `fouralldb-client`.

## Para quem é

- **Engenheiros de IA construindo RAG / GraphRAG / memória de agentes:** busca híbrida semântica + lexical, relações de grafo, arquivos-fonte e citações num só armazenamento.
- **Desenvolvedores de agentes e automações:** CLI JSON e API HTTP determinísticos, códigos de erro estáveis, ingestão idempotente, limites e cancelamento no servidor.
- **Equipes de conhecimento, pesquisa e engenharia:** coleções locais de PDFs, Markdown, notas e binários que precisam continuar pesquisáveis e explicáveis.
- **Auditoria, compliance e perícia:** log de evidência append-only, checkpoints assinados, provas de registro/busca/ausência verificadas offline e fronteira explícita (evidência prova existência/ausência, não verdade).
- **Ambientes self-hosted, offline e sensíveis à privacidade:** embeddings só em CPU, sem serviços externos, implantação de nó único sob systemd.

**Quando não usar:** o 4allDB não é um cluster OLTP/OLAP distribuído, substituto direto de PostgreSQL nem um motor de transações multi-statement. A versão 0.5.1 é de nó único, sem replicação/sharding, sem criptografia em repouso e sem transações multi-statement: veja [limites e não-objetivos](docs/guide/operations.md#limits-of-version-1) e [operações](docs/guide/operations.md).

## O modelo de registro

Um **registro** do 4allDB é a tupla **(D, V, G, B)**:

| Parte | O que guarda | Quem escreve |
|---|---|---|
| **D: documento** | Objeto JSON sem schema (RFC 8259), até 16 MiB por padrão. Filtro por caminho com ponto, índices secundários/únicos. Chaves de topo com `_` são reservadas (`_id`, `_created`, `_updated`, `_version`, `_binary`). | Usuário |
| **V: vetores** | Uma **nota** em texto livre (UTF-8, até 1 MiB) dividida em passagens de ~200 palavras com sobreposição; o modelo embutido gera um vetor de 256 dimensões por passagem. `NOTE NEAR` pontua o registro pela melhor passagem. | Usuário escreve a nota; o 4allDB calcula os vetores |
| **G: grafo** | Texto Cypher ancorado em `self` (nó `Record`). Nós/arestas pertencem ao registro ou ficam compartilhados via `MERGE`; outros registros podem atravessar, mas não alterar. Sem `GRAPH`, um grafo gerado é gravado automaticamente. | Usuário e/ou 4allDB |
| **B: binário** | Zero ou um arquivo de qualquer tamanho: em stream, em chunks (FastCDC 1/4/16 MiB), verificado por BLAKE3, comprimido com zstd (`none`/`fast`/`balanced`/`high`/`ultra`), deduplicado por chunk, com leitura por faixa. Metadados são extraídos para `_binary`, passagens da nota e nós do grafo. | Usuário envia; o 4allDB armazena e enriquece |

**Atomicidade:** gravar um registro é tudo-ou-nada. Se o documento, a nota, o grafo ou o binário falhar na validação ou no armazenamento, nada é gravado. Vários registros num `INSERT` são atômicos como lote. Os IDs são **UUIDv7** ordenados no tempo.

**Enriquecimento automático** (nunca substitui dados do usuário; só acrescenta):

- Metadados em `_binary`: nome, tamanho, hash BLAKE3, media type (magic bytes primeiro), tamanho armazenado/compressão/taxa, chunks, hora de upload, avisos. Extratores por formato acrescentam `width/height/EXIF` de imagem, `pages/title/author` de PDF, tags/duração de áudio, entradas de ZIP/TAR.
- Uma frase automática na nota por idioma suportado (`en-US`, `pt-BR`), para o arquivo ser encontrado nos dois.
- Grafo: `(self)-[:HAS_BINARY]->(:Binary)-[:OF_TYPE]->(:MediaType)`, com `Binary` mesclado por hash: uploads do mesmo arquivo compartilham um nó.
- **Grafo gerado** mesmo sem `GRAPH` explícito: label da collection, `REFERS_TO` para registros existentes por ID, `HAS_<FIELD>` para campos curtos/listas (author, category, city, publisher…), `LINKS_TO` para domínios de URL, `IN_LANGUAGE`; campos de segredo são excluídos.

## Início rápido

**Binários prontos** (Linux x86_64 e aarch64, glibc 2.31+: Debian 11+, Ubuntu 20.04+, RHEL 9+, Raspberry Pi OS 64 bits):

```sh
curl -fsSL https://4alldb.com/install.sh | sh   # confere o SHA-256, instala 4alldbd + 4alldb e inicia o serviço systemd
sudo cat /etc/4alldb/4alldbd.env                # senha do primeiro administrador (somente root)
4alldb --user admin
```

Tarballs, `SHA256SUMS` e `download-manifest.json` acompanham cada [release](https://github.com/4alldb/4alldb/releases/latest).

**Docker** (amd64 e arm64). Dentro do container o servidor escuta só em loopback (bind remoto exige TLS); use o cliente incluído via `docker exec`:

```sh
docker run -d --name 4alldb -v 4alldb-data:/data -e FOURALLDB_ADMIN_PASSWORD='escolha-uma-senha-forte' ghcr.io/4alldb/4alldb
docker exec -it -e FOURALLDB_PASSWORD='escolha-uma-senha-forte' 4alldb 4alldb --user admin
```

**A partir do código-fonte:** Rust stable 1.100+ e compilador C (zstd, aws-lc-rs); o workspace também compila em macOS/Windows.

```sh
git clone https://github.com/4alldb/4alldb.git 4alldb && cd 4alldb
sudo scripts/install.sh            # compila release, instala /usr/local/bin/4alldbd e 4alldb, inicia o serviço systemd
```

Sem systemd (árvore de build):

```sh
cargo build --release
FOURALLDB_ADMIN_PASSWORD='escolha-uma-senha-forte' target/release/4alldbd --data-dir ./data &
FOURALLDB_PASSWORD='escolha-uma-senha-forte' target/release/4alldb --user admin
```

Insira um registro atômico e consulte os quatro planos de dados:

```sql
CREATE COLLECTION library;

INSERT INTO library
  DOC {"title": "Designing Data-Intensive Applications", "year": 2017, "tags": ["data", "architecture"]}
  NOTE "A practical guide to reliable, scalable and maintainable data systems."
  GRAPH $$
    SET self:Book, self.title = 'Designing Data-Intensive Applications'
    MERGE (a:Author {name: 'Martin Kleppmann'})
    CREATE (self)-[:WRITTEN_BY]->(a)
    MERGE (t:Topic {name: 'data systems'})
    CREATE (self)-[:MENTIONS]->(t)
  $$
  BINARY STREAM 'cover.jpg' COMPRESSION balanced;   -- arquivo opcional

FIND IN library
  WHERE DOC.year >= 2015
    AND NOTE NEAR "reliable scalable data systems" MIN SCORE 0.2
    AND GRAPH MATCH (self)-[:MENTIONS]->(:Topic {name: 'data systems'})
  RETURN DOC.title, SCORE, BINARY.name
  ORDER BY SCORE DESC
  LIMIT 5;
```

Modo JSON de execução única para scripts e agentes:

```sh
4alldb --user admin --json -c "SHOW COLLECTIONS"
4alldb --user admin --json -c 'FIND IN library WHERE DOC.year >= $y AND NOTE NEAR $q RETURN DOC.title, SCORE LIMIT 5' \
  --param y=2015 --param q='"data systems"'
```

Códigos de saída: `0` ok, `1` erro de statement (JSON de erro em stdout), `2` erro de conexão/uso.

### Busque dentro dos seus arquivos

```sh
4alldb ingest ~/manuais --collection manuais         # PDF, TXT, MD: um registro por página; outros arquivos: um registro com o binário
4alldb search manuais "como pedir férias"             # mostra arquivo:página, score e o trecho (híbrido por padrão)
```

- Idempotente pelo hash BLAKE3 do arquivo: repetir só carrega o que mudou; cargas interrompidas são completadas.
- Texto de PDF via `pdftotext`; `--ocr` lê páginas digitalizadas com `pdftoppm` + `tesseract`.
- `search --mode hybrid|lexical|vector`: use `lexical` para nomes e identificadores, `vector` para significado.

### Agentes via HTTP

Habilite `http_port = 16181` (desligado por padrão), crie um token e chame a API JSON sem estado:

```sh
4alldb --user admin -c "CREATE TOKEN FOR admin"        # segredo exibido uma única vez
export FOURALLDB_TOKEN='<token>'

curl -sS -H "Authorization: Bearer $FOURALLDB_TOKEN" http://127.0.0.1:16181/v1/server
curl -sS -H "Authorization: Bearer $FOURALLDB_TOKEN" -H 'Content-Type: application/json' \
  -d '{"text":"FIND IN manuais WHERE NOTE NEAR $q RETURN DOC.title, SCORE LIMIT 5","params":{"q":"pedido de férias"}}' \
  http://127.0.0.1:16181/v1/query
```

A API HTTP tem [contrato OpenAPI](docs/spec/http-api.yaml); outras linguagens podem implementar o [protocolo de frames de 9 bytes](docs/spec/protocol.md); em Rust, use a crate `fouralldb-client`. Veja o [guia para agentes de IA](docs/guide/agents.md).

## Recursos

### 4QL: uma linguagem sobre D, V, G e B

- **Filtros estruturados:** caminhos com ponto atravessando arrays, comparações, `IN`, `CONTAINS`, `EXISTS`, `NOT/AND/OR`, `META.*` (metadados reservados) e campos `BINARY.*`.
- **Busca semântica e lexical:** `NOTE NEAR` com `USING HYBRID` (padrão: cosseno + escore lexical), `USING VECTOR` (cosseno da melhor passagem) ou `USING LEXICAL` (BM25); `MIN SCORE`, `TOP k`, `LIMIT`, `ORDER BY SCORE`.
- **Predicados de grafo:** `GRAPH MATCH (self)-[:REL*1..2]->(...)` combina travessia com filtros e vetores no mesmo `WHERE`.
- **Consultas de grafo:** `CYPHER $$ MATCH ... RETURN ... ORDER BY ... SKIP/LIMIT $$` com `count/collect/min/max/sum/avg` e caminhos limitados (máx. 10 saltos por padrão).
- **Escopo multi-collection:** `FIND IN *`, `FIND IN a, b`, `FIND IN 'prefixo*'`; `SCORE` comparável entre collections; busca vetorial paralela por collection.
- **Escritas seguras:** parâmetros `$name`; lotes `INSERT` atômicos; `IF VERSION` para concorrência otimista; `EXPECT n` aborta tudo se a contagem divergir; `MAX` limita escritas em massa; `UPDATE`/`DELETE` multi-collection são simulação a menos que `EXPECT` seja dado; statements em massa emitem log de auditoria.
- **Planejar e descobrir:** `EXPLAIN` mostra caminho de acesso, índices escolhidos e custo; `DESCRIBE` mostra campos, contagens, índices e amostra; `HELP` documenta cada statement com exemplo.
- **Contrato estável:** toda resposta tem `status`, `counts`, `elapsed_ms`, `warnings`, `summary`, `rows`, `extra`; todo erro tem `code` estável, `message`, `line`, `column`, `fragment`, `hint`. Texto e JSON têm conteúdo idêntico; verbosidade `quiet`/`brief`/`full`/`debug`.

### Camada de binários e evidência do arquivo-fonte

- **Stream nos dois sentidos** com memória limitada: arquivos maiores que a RAM do servidor são suportados; `FETCH BINARY ... RANGE a..b` lê só os chunks necessários.
- **Chunking content-defined** (FastCDC), BLAKE3 por chunk e por arquivo verificado em toda leitura, compressão zstd que pula chunks incompressíveis, deduplicação com contagem de referências, packs append-only de ~1 GiB e `COMPACT`.
- **Pipeline de extratores** para imagens (tamanho + EXIF), PDFs (páginas/título/autor), áudio (duração/título/artista/álbum) e ZIP/TAR (entradas) com limites de tempo/memória; extrator que falha nunca aborta o insert.
- **Ingestão idempotente** de pastas com `4alldb ingest` e busca com fonte via `4alldb search`, citando `arquivo:página`.

### Evidência e auditoria

- Cada inclusão, atualização e exclusão de registro acrescenta uma folha a um **log de Merkle append-only** na mesma transação da escrita.
- Checkpoints assinados com **ML-DSA-65** (FIPS 204, pós-quântico); a chave fica fora do banco e fora dos backups.
- `PROVE RECORD FROM c ID $id [WITH PAYLOAD]`, `PROVE FIND ...` e `PROVE ABSENCE RECORD ...` retornam bundles; `4alldb verify bundle.json --key public_key` verifica **offline**.
- `PROVE INSIGHT` prova que um resultado de descoberta foi produzido pelo motor num estado da árvore.
- A evidência cobre JSON canônico, nota NFC, grafo possuído, hash e metadados do binário. Prova **existência/ausência**, não verdade nem causalidade; vetores e camada derivada ficam fora do hash do registro de propósito.

### Descoberta de padrões e camada derivada

- `DISCOVER [ON collection] [KIND kind] [TOP n]` relata insights estatisticamente fundamentados com score, suporte, método, versão e explicação em `en-US`/`pt-BR`:
  `entity`, `property`, `identifier`, `date`, `reference`, `text`, `dependency`, `cooccurrence`, `anomaly`, `burst`, `community`, `hotspot`, `link`, `bridge`, `topic`, `affinity`, `duplicate`.
- `RELATED TO collection ID $id [TOP k]` lista registros relacionados e explica o motivo (entidades compartilhadas, com peso maior para as raras).
- **Determinístico, sem LLM e sem rede:** apenas estatística, algoritmos de grafo e o embedding local, com memória fixa e complexidade limitada. Achados nunca alteram registros, grafo do usuário nem evidência.
- **Camada derivada é cache:** reconstruível e ignorada sem mudar consultas; `WITH DERIVED` sobrepõe links implícitos só na consulta; `SHOW GRAPH RULES`, `DERIVE STATUS`, `PIN`/`DROP GRAPH RULE` e `DERIVE REBUILD` controlam.
- **Grafo gerado** entrega relações desde o primeiro registro sem escrever Cypher. Regras podem amadurecer para o grafo gerado (`derive = suggest|auto|off`).
- **Guarda de segredos:** campos com aparência de credencial nunca chegam ao grafo gerado, camada derivada, insights, explicações ou logs; `MARK/UNMARK/SHOW SECRETS` gerencia caminhos fechados.

### Operação, segurança e i18n

- **Executável nativo único:** servidor `4alldbd` (~86,5 MiB em release com o modelo) + CLI `4alldb` (~13,7 MiB), unidade systemd incluída.
- **Durabilidade à prova de crash:** registros comitados sobrevivem a kill/queda de energia; corrupção de chunk é detectada por BLAKE3; formato de armazenamento versionado (formato 3 atual).
- **Segurança por padrão:** bind `127.0.0.1:16180`; bind remoto exige TLS (rustls) com troca de chaves pós-quântica híbrida `X25519MLKEM768` (com fallback para X25519 em clientes antigos); senha de admin em Argon2 e tokens de API; limites de statement/resultado/tempo/conexões/memória; redação de segredos no log de consultas lentas e na saída derivada; parsers 4QL e Cypher com fuzz.
- **Backup e transferência:** `BACKUP TO` gera cópia consistente com o servidor rodando; `4alldbd restore` offline verifica cada arquivo e contagem contra `MANIFEST.json`; `EXPORT`/`IMPORT` geram bundles portáteis; `COMPACT` libera chunks sem referência.
- **Observabilidade:** logs estruturados (`tracing`), `STATS`, log de consultas lentas com redação, `EXPLAIN`, avisos por consulta.
- **i18n:** mensagens, resumos, `HELP`/`DESCRIBE`, shell e logs administrativos em `en-US` e `pt-BR`; palavras-chave, códigos de erro, campos JSON, chaves reservadas e labels de grafo nunca são traduzidos.

## Desempenho medido

Medido num notebook de 2 núcleos/4 threads com **disco SATA rotacional** (fsync ≈ 99 ms), build release, Rust 1.100; metodologia, metas e objetivos não atingidos em [docs/benchmarks.md](docs/benchmarks.md).

| Cenário | Resultado |
|---|---|
| Executável do servidor com tabela de embedding | **86,5 MiB** x86_64 / 84 MiB aarch64 (CLI `4alldb`: 13,7 MiB), só libc/libm/libgcc_s |
| Memória ociosa | **< 64 MiB** |
| Inicialização, banco vazio | **< 1 s** |
| `GET` por ID, p99 | **298 µs** em HDD · 174 µs em RAM |
| Embedding de passagem de 200 palavras, 1 núcleo | **98 µs** |
| `NOTE NEAR` top-10 em 1.000.000 de vetores, p95 | **0,99 ms** |
| Inserts em lote (1.000 registros) | **3.016/s** em HDD · **6.168/s** em RAM |
| Upload de binário, `fast`, arquivo de 4 GiB | **136 MB/s** nesta máquina de 2 núcleos com SATA (meta de 200 MB/s não atingida aqui) |

Nota honesta: inserts unitários duráveis no mesmo disco rotacional ficam em ~6/s porque cada commit espera dois fsyncs; em RAM o mesmo código alcança 1.443 inserts unitários/s.

## Documentação

Comece no **[hub de documentação](docs/README.md)**: caminhos de leitura por papel, mapa de recursos e índice de receitas.

| Documento | Conteúdo |
|---|---|
| [docs/README.md](docs/README.md) | Mapa de recursos, conceitos em 60 segundos, caminhos por papel |
| [docs/guide/agents.md](docs/guide/agents.md) | Contrato para agentes/desenvolvedores: envelope JSON, recuperação de erros, receitas de busca, escritas, evidência, descoberta |
| [docs/guide/4ql-reference.md](docs/guide/4ql-reference.md) | Todos os statements, condições, regras de binário/metadados, códigos de erro, limites, evidência e descoberta |
| [docs/tutorial.md](docs/tutorial.md) | Tutorial prático (Português) da instalação à evidência |
| [docs/spec/4ql.ebnf](docs/spec/4ql.ebnf) | Gramática da 4QL (EBNF) |
| [docs/spec/cypher-subset.md](docs/spec/cypher-subset.md) | Subconjunto openCypher 9 suportado e regras de posse |
| [docs/spec/protocol.md](docs/spec/protocol.md) | Protocolo de rede para outras linguagens |
| [docs/spec/http-api.yaml](docs/spec/http-api.yaml) | Contrato OpenAPI da API HTTP v1 |
| [docs/spec/storage-formats.md](docs/spec/storage-formats.md) | Formatos em disco e layout dos dados |
| [docs/guide/operations.md](docs/guide/operations.md) | Configuração, TLS, backup/restore, chave de evidência, camada derivada, limites |
| [docs/benchmarks.md](docs/benchmarks.md) | Desempenho medido e metas |
| [docs/examples/colecoes-relacionadas.4ql](docs/examples/colecoes-relacionadas.4ql) | Exemplo de grafo + vetor + documento entre collections |

## Estado atual e limites

- **Versão:** 0.5.1 (pré-1.0; formato de armazenamento 3). Interfaces ainda podem evoluir; mudanças disruptivas são documentadas no [CHANGELOG.md](CHANGELOG.md).
- **Implantação:** nó único, Linux x86_64/aarch64 para o serviço; macOS/Windows compilam do código. Sem replicação, sharding, criptografia em repouso, transações multi-statement ou uploads retomáveis nesta versão.
- **Edição community:** banco `default`, conta `admin` e seus tokens, armazenamento interno de binários, 4QL completa, grafo, descoberta, evidência, API HTTP, backup/restore, export/import. Uma edição avançada com recursos adicionais é distribuída separadamente; veja [NOTICE](NOTICE).

## Licença

O 4allDB é open source sob a **[GNU AGPL v3](LICENSE)** (`AGPL-3.0-only`), com licenciamento comercial disponível com o detentor dos direitos.

| Você quer | Pode? |
|---|---|
| Usar de graça, inclusive em empresa ou produto comercial | ✅ |
| Modificar para uso privado | ✅ |
| Distribuir, ou oferecer versão modificada como serviço em rede | ✅ se publicar o código-fonte sob AGPL-3.0 |
| Embutir, ou ligar o `fouralldb-client`, em software fechado | ❌ exige licença comercial |
| Usar o nome ou o logo 4allDB no seu produto ou fork | ❌ |

Detalhes em [LICENSING.md](LICENSING.md) (em inglês; o texto da [LICENSE](LICENSE) prevalece). Licenças comerciais e a edição avançada: veja [NOTICE](NOTICE).

## Comunidade

[Contribuir](CONTRIBUTING.md) · [Código de conduta](CODE_OF_CONDUCT.md) · [Política de segurança](SECURITY.md) · [Discussões](https://github.com/4alldb/4alldb/discussions) · [Boas primeiras issues](https://github.com/4alldb/4alldb/labels/good%20first%20issue)
