# Provider Setup

Use HBSE-routed providers for credentialed production use. Direct API-key providers may be disabled depending on runtime policy.

Commands:

- `vegvisir setup --guided`
- `vegvisir setup --check`
- `vegvisir setup --doctor`
- `/providers`
- `/provider diagnose [provider]`
- `/model compare <model...>`
- `/auth <provider>`

## OpenAI SSO session continuity

Use `/auth openai-sso-status` to check local sign-in. `/auth openai-sso` reuses a saved profile. Model discovery and requests refresh expiring access tokens on demand. Use `/auth openai-sso --force` to switch accounts or replace an invalid grant, and `/auth openai-sso-logout` to remove the local session.

All launchers should use the same data root. The app uses `VEGVISIR_HOME` when set, otherwise `${XDG_DATA_HOME:-$HOME/.local/share}/vegvisir`. An explicit provider `auth_root` takes precedence. Credentials are stored in `auth/openai_sso.json` inside that root. To deliberately use an older profile stored under `~/.vegvisir/auth`, set the provider's `auth_root` to the absolute path of that legacy root. Different profiles are never merged. Rebuilding, switching projects and changing branches do not require copying the credential file.

Refresh operations use a separate file lock. Each writer checks the saved session again before contacting the issuer and atomically replaces the file only after receiving usable credentials. A failed refresh leaves the prior session in place.
