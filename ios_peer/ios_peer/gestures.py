"""Mouse and touchpad events as finger contacts.

Positions are fractions (0..1) of the picture the client shows. The button meanings match the
Android side of the app: right click is a long press and the middle button is Home.
"""

import asyncio
from collections.abc import Awaitable, Callable
from typing import NamedTuple

TYPE_MOVE, TYPE_DOWN, TYPE_UP, TYPE_WHEEL, TYPE_TRACKPAD = 0, 1, 2, 3, 4
BUTTON_LEFT, BUTTON_RIGHT, BUTTON_MIDDLE = 1, 2, 4

LONG_PRESS_S = 0.6
SCROLL_STEP_PX = 90
SCROLL_TICK_S = 1 / 60
# The finger rests before it lifts, or iPadOS would keep the page coasting after every step.
SCROLL_REST_TICKS = 5
SCROLL_MARGIN = 0.04


class Contact(NamedTuple):
    id: int
    x: float
    y: float
    touching: bool = True


class Gestures:
    def __init__(
        self,
        touch: Callable[[list[Contact]], Awaitable[None]],
        button: Callable[[str], Awaitable[None]],
        size: Callable[[], tuple[int, int]],
    ) -> None:
        self._touch = touch
        self._button = button
        self._size = size
        self._x = self._y = 0.5
        self._down = False
        self._scroll_left = (0.0, 0.0)
        self._scroll_task: asyncio.Task[None] | None = None
        self._press_task: asyncio.Task[None] | None = None

    async def mouse(self, mask: int, x: int, y: int) -> None:
        kind, buttons = mask & 7, mask >> 3
        if kind == TYPE_WHEEL:
            sign = lambda v: (v > 0) - (v < 0)  # noqa: E731
            self._scroll(sign(x) * SCROLL_STEP_PX, sign(y) * SCROLL_STEP_PX)
            return
        if kind == TYPE_TRACKPAD:
            self._scroll(x, y)
            return
        if kind not in (TYPE_MOVE, TYPE_DOWN, TYPE_UP):
            return
        if kind == TYPE_MOVE:
            # Buttons act where the last move went; the position they carry themselves is always 0,0.
            width, height = self._size()
            self._x = min(max(x / width, 0.0), 1.0)
            self._y = min(max(y / height, 0.0), 1.0)
            if self._down:
                await self._touch([Contact(0, self._x, self._y)])
        elif buttons == BUTTON_LEFT:
            if kind == TYPE_DOWN:
                await self._finish_background()
                self._down = True
            elif not self._down:
                return
            else:
                self._down = False
            await self._touch([Contact(0, self._x, self._y, self._down)])
        elif kind == TYPE_UP and buttons == BUTTON_RIGHT and not self._down:
            await self._finish_background()
            self._press_task = asyncio.create_task(self._long_press(self._x, self._y))
        elif kind == TYPE_UP and buttons == BUTTON_MIDDLE:
            await self._button("home")

    async def release_all(self) -> None:
        await self._finish_background()
        if self._down:
            self._down = False
            await self._touch([Contact(0, self._x, self._y, False)])

    async def _long_press(self, x: float, y: float) -> None:
        await self._touch([Contact(0, x, y)])
        try:
            await asyncio.sleep(LONG_PRESS_S)
        finally:
            await self._touch([Contact(0, x, y, False)])

    def _scroll(self, dx: float, dy: float) -> None:
        if self._down or (self._press_task and not self._press_task.done()):
            return
        self._scroll_left = (self._scroll_left[0] + dx, self._scroll_left[1] + dy)
        if self._scroll_task is None or self._scroll_task.done():
            self._scroll_task = asyncio.create_task(self._scroll_loop())

    async def _scroll_loop(self) -> None:
        """Drags a finger by what was scrolled, lifting and re-placing it at the screen edge."""
        start = tuple(min(max(v, 0.2), 0.8) for v in (self._x, self._y))
        x, y = start
        await self._touch([Contact(0, x, y)])
        rest = 0
        try:
            while rest < SCROLL_REST_TICKS:
                await asyncio.sleep(SCROLL_TICK_S)
                left_x, left_y = self._scroll_left
                if abs(left_x) < 1 and abs(left_y) < 1:
                    self._scroll_left = (0.0, 0.0)
                    rest += 1
                    continue
                rest = 0
                step_x, step_y = left_x / 2, left_y / 2
                if abs(step_x) < 1 and abs(step_y) < 1:
                    step_x, step_y = left_x, left_y
                width, height = self._size()
                new_x, new_y = x + step_x / width, y + step_y / height
                if not all(SCROLL_MARGIN <= v <= 1 - SCROLL_MARGIN for v in (new_x, new_y)):
                    await self._touch([Contact(0, x, y, False)])
                    x, y = start
                    await self._touch([Contact(0, x, y)])
                    # A step longer than the whole way from the start can never fit.
                    limit = 0.15
                    step_x = min(max(step_x, -limit * width), limit * width)
                    step_y = min(max(step_y, -limit * height), limit * height)
                    new_x, new_y = x + step_x / width, y + step_y / height
                x, y = new_x, new_y
                self._scroll_left = (left_x - step_x, left_y - step_y)
                await self._touch([Contact(0, x, y)])
        finally:
            self._scroll_left = (0.0, 0.0)
            await self._touch([Contact(0, x, y, False)])

    async def _finish_background(self) -> None:
        for task in (self._scroll_task, self._press_task):
            if task is not None and not task.done():
                task.cancel()
                await asyncio.gather(task, return_exceptions=True)
