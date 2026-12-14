# Licensing

4alldb is open source under the [GNU Affero General Public License v3.0 only](LICENSE) (`AGPL-3.0-only`), with commercial licenses available from the copyright holder (see [NOTICE](NOTICE)).

This page is a plain-language summary. It is not legal advice and it adds no terms: **the [LICENSE](LICENSE) text prevails**.

## Allowed

- Use 4alldb for any purpose, **including commercial use**, at no cost.
- Run it inside your company, on any number of machines.
- Study and modify the source.
- Sell support, consulting, hosting or integration services around it.
- Distribute copies, modified or not, **under AGPL-3.0**.

## Your obligations

| If you | You must |
|---|---|
| Use it unmodified, or modify it only for private use | Publish nothing. |
| Distribute it (binary, image, appliance, bundled product) | Provide the complete corresponding source under AGPL-3.0, keep copyright and license notices, and mark your changes. |
| Modify it and let users interact with it over a network (SaaS, API, hosted service) | Offer those users the source of your modified version (section 13). |
| Include 4alldb code in your program | License the combined work under AGPL-3.0. |

## Not allowed without a commercial license

- Shipping 4alldb, or a work based on it, as closed source.
- Offering a modified 4alldb as a network service while withholding its source.
- Re-licensing it under other terms (MIT, proprietary, BSL, etc.).
- Removing copyright, license or warranty notices.

## Your application and your data

- Your records, binaries and 4QL/Cypher scripts are yours. The license does not cover them.
- A separate program that only talks to the server over the [wire protocol](docs/spec/protocol.md), with no 4alldb code in it, is generally not considered a derivative work.
- **The Rust client crate `fouralldb-client` is also AGPL-3.0-only.** A program that links it is a combined work under the AGPL. For closed-source applications, implement the protocol yourself or get a commercial license.

## Commercial license

For use without the AGPL obligations, or for the advanced edition (distributed separately, not part of this repository), contact the repository owner through their GitHub profile.

## Name and logo

The license covers the code. It grants no right to use the **4alldb / 4allDB** name or logo ([docs/brand/](docs/brand/)) as your own brand. You may use the name to refer to this project. A fork or hosted service must use a different name and must not suggest endorsement.

## Third-party components

Dependencies are permissively licensed (enforced by [deny.toml](deny.toml)). The embedded model assets are MIT: see [assets/NOTICE.md](crates/fouralldb-core/assets/NOTICE.md).

## No warranty

4alldb is provided "as is" (LICENSE, sections 15 and 16).
