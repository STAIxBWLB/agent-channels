#!/usr/bin/env python3
"""Interactive Telegram login for the io-telegram skill."""

from __future__ import annotations

import argparse
import asyncio
import sys

sys.dont_write_bytecode = True  # an exported skill folder stays as it was exported
from telegram_monitor import Parser, add_session_options, open_client, run  # noqa: E402


async def login(args: argparse.Namespace) -> None:
    client = open_client(args)
    await client.start()
    print("Telegram session ready")
    await client.disconnect()


def main() -> int:
    parser = Parser(description="Authorize a Telegram session")
    add_session_options(parser)
    args = parser.parse_args()
    return run(lambda: asyncio.run(login(args)), "telegram_auth_failed")


if __name__ == "__main__":
    raise SystemExit(main())
