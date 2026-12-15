<p align="center">
  <img src="docs/brand/banner.svg" alt="4allDB: um registro para documento, vetores, grafo e binário" width="100%">
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: AGPL-3.0-only" src="https://img.shields.io/badge/license-AGPL--3.0--only-00D9FF?labelColor=0F1B3C"></a>
  <img alt="Rust 1.100+" src="https://img.shields.io/badge/rust-1.100%2B-00D9FF?labelColor=0F1B3C&logo=rust">
  <img alt="Linux x86_64 and aarch64" src="https://img.shields.io/badge/linux-x86__64%20%7C%20aarch64-00D9FF?labelColor=0F1B3C&logo=linux&logoColor=white">
  <img alt="i18n: en-US and pt-BR" src="https://img.shields.io/badge/i18n-en--US%20%7C%20pt--BR-00D9FF?labelColor=0F1B3C">
</p>

<p align="center">
  <a href="#instalação">Instalação</a> ·
  <a href="#início-e-primeira-consulta">Início rápido</a> ·
  <a href="#documentação">Documentação</a> ·
  <a href="#licença">Licença</a> ·
  <a href="CONTRIBUTING.md">Contribuir</a> ·
  <a href="SECURITY.md">Segurança</a> ·
  <a href="README.md">English</a>
</p>

# 4allDB

**Um servidor de banco de dados multimodelo para pessoas, agentes de IA e aplicativos: um registro, quatro tipos de dado, uma linguagem de consulta.**

Um **registro** do 4allDB guarda:

| Parte | O que é |
|---|---|
| **D** — documento | Um objeto JSON, sem schema. |
| **V** — vetores | Uma **nota** em texto livre; o 4allDB gera os vetores com o modelo de embedding interno (CPU, sem rede). |
| **G** — grafo | Texto Cypher que liga o registro (`self`) a outros nós. |
| **B** — binário | Um arquivo opcional de qualquer tamanho, dividido em chunks, deduplicado e comprimido. Os metadados são extraídos automaticamente. |

Pessoas e agentes de IA usam uma só linguagem, a **4QL**, pela porta TCP **16180**. As mensagens existem em en-US e pt-BR ([English](README.md)).

## Instalação

Requisitos: Linux x86_64 ou aarch64, Rust stable 1.100+, compilador C (para zstd e ring), systemd.

```sh
git clone <este repositório> 4alldb && cd 4alldb
sudo scripts/install.sh          # compila em release, instala /usr/local/bin/4alldbd e 4alldb, inicia o serviço
sudo cat /etc/4alldb/4alldbd.env # senha gerada do primeiro administrador
```

Sem systemd: `cargo build --release` e depois `FOURALLDB_ADMIN_PASSWORD=... target/release/4alldbd --data-dir ./data`.

## Início e primeira consulta

```sh
export FOURALLDB_PASSWORD='<senha do admin>'
4alldb --user admin --lang pt-BR    # shell interativo (histórico, várias linhas, completação, cor, paginador, Ctrl-C cancela uma consulta; \? lista os comandos)
```

```sql
CREATE COLLECTION books;
INSERT INTO books
  DOC {"title": "Duna", "year": 1965}
  NOTE "Romance de ficção científica sobre política num planeta deserto."
  GRAPH $$ SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a) $$
  BINARY STREAM 'capa_duna.jpg';
FIND IN books WHERE NOTE NEAR "política num planeta deserto" RETURN DOC.title, SCORE LIMIT 5;
```

Modo de execução única para scripts e agentes: `4alldb --user admin --json -c "SHOW COLLECTIONS"` (códigos de saída 0 ok, 1 erro de statement, 2 erro de conexão).

As palavras-chave da 4QL, os códigos de erro e os campos JSON são sempre em inglês; só as mensagens mudam de idioma.

## Busque dentro dos seus arquivos

```sh
4alldb --user admin ingest ~/manuais --collection manuais     # PDF, TXT, MD: um registro por página
4alldb --user admin search manuais "como pedir férias"        # mostra arquivo:página e o trecho
```

Repetir só carrega o que mudou. O texto de PDF usa `pdftotext` (poppler-utils); `--ocr` lê também páginas digitalizadas com `pdftoppm` e `tesseract`.

## Documentação

Veja a tabela no [README em inglês](README.md#documentation): referência 4QL, gramática, subconjunto Cypher, protocolo, formatos, guia de operações, guia para agentes e benchmarks.

## Desenvolvimento

`scripts/ci.sh` roda fmt, clippy, todos os testes e as verificações de manutenção, segredos e rastreabilidade. `scripts/demo.sh` roda uma demonstração completa num servidor temporário.

## Um espaço, muitas coleções (espaço único, fase 1)

Consulte, atualize e apague em todas as coleções de uma vez: `FIND IN * WHERE ... RETURN DOC.title, SCORE, COLLECTION` (scores comparáveis entre coleções), salvaguardas de simulação/`EXPECT`/`MAX` para escritas em massa, `NOTE NEAR` paralelo sobre todas as coleções com aviso `VEC-STALE-MODEL` para vetores de modelo antigo e log de auditoria para statements em massa. Veja `docs/guide/4ql-reference.md`.

## Licença

O 4allDB é open source sob a [GNU AGPL v3](LICENSE) (`AGPL-3.0-only`).

| Você quer | Pode? |
|---|---|
| Usar de graça, inclusive em empresa ou produto comercial | ✅ |
| Modificar para uso privado | ✅ |
| Distribuir, ou oferecer versão modificada como serviço em rede | ✅ se publicar o código-fonte sob AGPL-3.0 |
| Embutir, ou ligar o `fouralldb-client`, em software fechado | ❌ exige licença comercial |
| Usar o nome ou o logo 4allDB no seu produto ou fork | ❌ |

Detalhes em [LICENSING.md](LICENSING.md) (em inglês; o texto da [LICENSE](LICENSE) prevalece). Licenças comerciais e edição avançada: veja [NOTICE](NOTICE).

## Comunidade

[Contribuir](CONTRIBUTING.md) · [Código de conduta](CODE_OF_CONDUCT.md) · [Política de segurança](SECURITY.md)
