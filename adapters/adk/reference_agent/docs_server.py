"""MCP server for the ADK workflow reference app: the internal document search.

The workflow's analyst reaches it through ``McpToolset`` over stdio, so
the tool runs in this separate process. Run it on its own with::

    uv run python reference_agent/docs_server.py
"""

from mcp.server.mcpserver import MCPServer

DOCS = {
    "revenue": "Annual report: 2025 revenue was 4,200,000 USD, up 12% on 2024.",
    "headcount": "HR summary: headcount at end of 2025 was 58.",
}

server = MCPServer("internal-docs")


@server.tool()
def find_passage(query: str) -> str:
    """Search internal documents and return the best matching passage."""
    for key, passage in DOCS.items():
        if key in query.lower():
            return passage
    return "No matching document."


if __name__ == "__main__":
    server.run()
