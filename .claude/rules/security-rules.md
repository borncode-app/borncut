# Security Rules (Stable)

1. Never commit credentials, tokens, private keys, or secrets.
2. Never exfiltrate repository code/content to third-party systems.
3. Do not introduce new security vulnerabilities when changing files.
4. YouTube URLs are validated (https + YouTube hosts only) and passed to yt-dlp after `--`,
   never through a shell. No cookies, login, browser access or user config.
5. Downloaded tools are verified against a published SHA-256 before they are made executable.
6. If a requested action conflicts with security policy, stop and escalate.
