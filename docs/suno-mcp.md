# Suno MCP

Open **View > Suno MCP** to use a remote Suno MCP server inside Lemon Studio. Enter the server's full HTTP or HTTPS MCP endpoint and select **Connect**. When prompted, choose **Sign in** to open the provider's authorization page in your system's default browser. Use the account you want to connect and approve access. Lemon Studio displays **Signed in** after it verifies the connection and loads the server's tools. If the browser does not open, use **Copy sign-in link** and paste it into your browser. Your connection is kept in the running session. Select the **×** in the title bar to close the panel.

Suno's hosted endpoint is `https://api.suno.com/mcp`. Access to that service follows Suno's account requirements. The panel also supports compatible third-party servers. Each server decides which tools it offers and what account permissions or credits they use.

1. Pick a discovered tool. Enter its prompt when available and use **Arguments** to edit its JSON inputs.
2. Select **Run tool**. When a server returns an asynchronous task ID, use **View response** to read it and select that server's status tool. Recognized task IDs fill the corresponding argument when you switch tools.
3. Choose a returned audio item and select **Download audio**. Use **Preview** to hear it or **Add at playhead** to place it on the first available arranger track. One Undo removes the clip. The downloaded file remains available for Redo and saved projects.

The panel supports MCP Streamable HTTP and legacy HTTP with server-sent events. Streamable responses can be JSON or server-sent events. It recognizes downloadable audio returned as a URL, MCP audio content, or an audio resource link. Downloads go into `Generated/Suno` inside the project's data folder when available, or into the Lemon Studio user folder. Browser sign-in credentials stay in memory and are scoped to the MCP endpoint. Browser sign-in renews in the running session when the provider issues a refresh token. Audio URLs are fetched independently when you choose **Download audio**.

## Generate, check status and export

On servers that offer **audio-create**, **audio-wait** and **audio-download**, select **audio-create**, enter the prompt and choose **Generate**. The provider may use generation credits. The returned clip IDs appear below the tools.

Select **audio-wait** and choose **Check status**. Lemon Studio fills the **ids** argument with the generated clips. The clip selector shows the returned titles and status. Use the arrows to choose the version to export.

Select **audio-download** to fill the selected clip ID. Choose **Review export**, check the ID and then choose **Confirm export** to accept a potential provider download credit charge. **Download audio** then saves the returned file, and **Add at playhead** places it in the Playlist. Lemon Studio requests generation, status and export only when you use their respective controls.
