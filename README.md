# Dreta's Personal Context MCP

Based on the incredible [YashwanthKamireddi/Skykeep](https://github.com/YashwanthKamireddi/Skykeep), Dreta's Personal Context MCP allows you to host your own MCP server for iCloud services (Mail, Notes, Reminders, Calendar, Contacts, iCloud Drive with iWork apps read-only support).

Unlike local-only MCP servers like Macuse, Dreta's Personal Context MCP is self-hosted online, and can be accessed anywhere without requiring an available Mac. This includes Claude Duet, ChatGPT Dots, and other scenarios where local MCP servers cannot be accessed.

Dreta's Personal Context MCP is also completely open source.

## Setup

1. Download the latest artifact from GitHub Actions.
2. Unzip the artifact you've downloaded onto your Linux server.
3. Install `icloud-mcp` to `/usr/local/bin/`.
4. Set up a systemd service for `icloud-mcp serve`. Set `ICLOUD_MCP_DATA=/var/lib/icloud-mcp`, `ICLOUD_MCP_LISTEN=127.0.0.1:8787` and `ICLOUD_MCP_TIMEZONE=Asia/Shanghai` as appropriate environmental variables. A sample systemd service definition is provided.
5. Set up a reverse proxy for iCloud MCP using Nginx or Apache. Configure HTTPS (with Let's Encrypt). A sample Apache configuration is provided.
6. Run `icloud-mcp login` (under the user you've set up with the systemd service) and follow the instructions.
7. Run `icloud-mcp mail` to add your email accounts as appropriate. If you want to access iCloud Mail, you'll need an app-specific password in your Apple Account.
8. Run `icloud-mcp token` to create an access token for your agent.
9. Add the MCP server to your agent, set up the access token under the `Authorization` header, and voila!
