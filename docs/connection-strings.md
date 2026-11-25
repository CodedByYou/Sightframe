# Connection strings

## Two layers of escaping

A connection string inside a config file is escaped twice:

1. **The connection string's own rules** (`DbConnectionStringBuilder`, shared by SqlClient, Npgsql and the Azure SDKs):
   - settings are `key=value` separated by `;`;
   - a value with `;`, leading or trailing spaces, a leading `=`, or a leading or trailing quote must be quoted, `"…"` or `'…'`;
   - a quote of the same kind inside a quoted value is doubled;
   - `=` in a key is written `==`.
2. **The file's rules:**
   - JSON needs `\\` for a backslash and `\"` for a quote;
   - XML attributes need `&amp;`, `&lt;` and `&quot;`.

`np_formats::connstr` handles the first layer and the `decode_*` / `json_string` / `xml_attr` functions handle the second. They keep a byte map from the decoded string back to the file, so problems are underlined where they are written.

## How it is checked against .NET

`crates/np-formats/tests/fixtures/connstr_dotnet.tsv` holds 6,000 strings and what .NET 10's `DbConnectionStringBuilder` made of each:
- 4,000 random mixes of `= ; " ' { }`, spaces, tabs, line breaks and control characters;
- 2,000 well-formed strings with quoted and unquoted values.

`reads_like_dotnet` requires the same verdict (readable or not), the same settings, and the same error position for every line.

Quoting was checked the other way: 3,000 random values with every special character, quoted by `quote_value` (`print_quoted`, an ignored test), all read back unchanged by .NET.

The app was also driven end to end:
1. A password `p;w"x&<y\z'` was typed into the editor for an appsettings.json and for a web.config, then applied and saved.
2. Both files were read back with `System.Text.Json` / `XDocument` and `DbConnectionStringBuilder`.
3. Both gave exactly that password, and every other line of both files was unchanged.

Things .NET accepts quietly that the Health panel flags:

| Written | What .NET does | Shown as |
|---|---|---|
| `Password=ab;cd;Database=App` | password `ab`, a setting named `cd;database`; SqlClient then says *Keyword not supported* | error, with a one-click quote fix in the editor |
| `Integrated Security=SSPI;User ID=sa` | User ID and Password ignored (documented) | warning |
| `Server=a;Data Source=b` | last one wins | warning |
| `"Server=sql01\test"` in JSON | `\t` is a tab | warning |
| `"Server=.\SQLEXPRESS"` in JSON | `\S` is not JSON: the file does not load | error (for any string in a JSON file) |

## Reusing connections across projects

**In the editor:**
- *Saved connections › Save this connection* keeps it in `connections.json` in the app's settings folder (or the portable `NotePadPro-data` folder).
- Every password, key, token and secret is stored empty.
- *Use the settings of…* loads a saved one over the current string and keeps the password the file already had for the same setting.
- *Edit › Add Connection String…* (or *Saved Connection Strings… › Add to this file*) writes it into another project:
  - in `appsettings.json`, as `ConnectionStrings:<Name>`;
  - in `web.config`, as an `<add>` in `<connectionStrings>`.
  - Either section is created when missing.

**On the server**, if many sites share one database, define it once instead of copying it into every site:

- **ASP.NET Core:** environment variables override `appsettings.json` by default.
  - `ConnectionStrings__Main` (or `SQLCONNSTR_Main`) becomes `ConnectionStrings:Main`.
  - Set it per application pool (IIS 10 and later), for example: `appcmd set config -section:system.applicationHost/applicationPools /+"[name='ApiPool'].environmentVariables.[name='ConnectionStrings__Main',value='…']" /commit:apphost`.
  - Or set it per site in `web.config` under `<aspNetCore><environmentVariables>`.
- **Windows sign-in** (Integrated Security with the app pool identity or a gMSA) removes the password from every config, so the shared part is only the server and database.

## Not covered yet

- Passwords are never stored. A stored password would need the Windows credential store (DPAPI) or the macOS Keychain; neither is built in, and the DPAPI code could not be compiled here.
- YAML values can be edited and copied in the dialog but not applied in place.
- Settings are checked by name only for SQL Server. A misspelt Npgsql or MySQL setting is not flagged.
- Checks need the key list, which is built for files under 1 MB or when the Keys panel is open.
