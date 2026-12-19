import { act, createElement, useLayoutEffect } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useTailPin } from "./use-scroll-follow";

const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

describe("tail pin paint ordering", () => {
  let container: HTMLDivElement;
  let root: Root;
  let resize: () => void;
  let following: boolean;
  let height: number;
  let top: number;
  let paintedTops: number[];
  let resumeCalls: number;
  const scrollRef = { current: null as HTMLDivElement | null };
  const atBottomRef = { current: true };
  const userPausedRef = { current: false };
  const isFollowing = () => following;
  const scrollToBottom = () => {
    top = height - 400;
  };
  const resumeFollow = () => {
    resumeCalls += 1;
    // Mirrors the hook: instant pin plus clearing the browsing pause.
    following = true;
    atBottomRef.current = true;
    userPausedRef.current = false;
    scrollToBottom();
  };
  const disconnect = vi.fn();

  /** The user scrolling up to read history: not following, not at bottom. */
  function pause() {
    following = false;
    atBottomRef.current = false;
    userPausedRef.current = true;
  }

  function Probe({
    count,
    revision = 0,
    turnStartedAt = null,
  }: {
    count: number;
    revision?: number;
    turnStartedAt?: number | null;
  }) {
    useTailPin({
      scrollRef,
      count,
      items: [],
      streaming: true,
      turnStartedAt,
      atBottomRef,
      userPausedRef,
      isFollowing,
      scrollToBottom,
      resumeFollow,
    });
    useLayoutEffect(() => {
      paintedTops.push(top);
    }, [count, revision]);
    return null;
  }

  beforeEach(() => {
    following = true;
    atBottomRef.current = true;
    userPausedRef.current = false;
    resumeCalls = 0;
    height = 1000;
    top = 0;
    paintedTops = [];
    disconnect.mockClear();
    vi.stubGlobal("requestAnimationFrame", vi.fn(() => 1));
    vi.stubGlobal("cancelAnimationFrame", vi.fn());
    vi.stubGlobal("ResizeObserver", class {
      constructor(callback: () => void) {
        resize = callback;
      }
      observe() {}
      disconnect = disconnect;
    });
    container = document.createElement("div");
    root = createRoot(container);
    scrollRef.current = document.createElement("div");
    scrollRef.current.innerHTML = '<div data-virtual-inner></div>';
  });

  afterEach(() => {
    act(() => root.unmount());
    vi.unstubAllGlobals();
  });

  it("pins appended rows before downstream layout effects see the viewport", () => {
    act(() => root.render(createElement(Probe, { count: 1 })));
    height = 1200;
    act(() => root.render(createElement(Probe, { count: 2 })));
    expect(paintedTops).toEqual([600, 800]);
  });

  it("pins a streaming commit without waiting for another animation frame", () => {
    act(() => root.render(createElement(Probe, { count: 1 })));
    height = 1080;
    act(() => root.render(createElement(Probe, { count: 1, revision: 1 })));
    expect(paintedTops.at(-1)).toBe(680);
  });

  it("corrects late measurements in the resize delivery, not the next paint", () => {
    act(() => root.render(createElement(Probe, { count: 1 })));
    height = 1172;
    act(() => resize());
    expect(top).toBe(772);
  });

  it("leaves history untouched while paused and disconnects on unmount", () => {
    act(() => root.render(createElement(Probe, { count: 1 })));
    pause();
    top = 200;
    height = 1500;
    act(() => {
      root.render(createElement(Probe, { count: 2 }));
      resize();
    });
    expect(top).toBe(200);
    expect(resumeCalls).toBe(0);
    act(() => root.unmount());
    expect(disconnect).toHaveBeenCalledOnce();
  });

  it("returns to the tail when a send lands while the user reads history", () => {
    // A settled turn: no turn start, so mounting is not a send.
    act(() => root.render(createElement(Probe, { count: 1 })));
    pause();
    top = 200;
    height = 1500;
    // Sending appends the prompt row and stamps turnStartedAt in one commit.
    act(() =>
      root.render(createElement(Probe, { count: 2, turnStartedAt: 200 })),
    );
    expect(resumeCalls).toBe(1);
    expect(top).toBe(1100);
  });

  it("keeps the viewport where the user left it when the reply grows", () => {
    act(() => root.render(createElement(Probe, { count: 1 })));
    pause();
    top = 200;
    height = 1500;
    // The turn is still live but no new send happened: do not steal the view.
    act(() =>
      root.render(createElement(Probe, { count: 2, turnStartedAt: 200 })),
    );
    expect(resumeCalls).toBe(1);
    pause();
    top = 200;
    height = 1900;
    act(() =>
      root.render(createElement(Probe, { count: 3, turnStartedAt: 200 })),
    );
    expect(resumeCalls).toBe(1);
    expect(top).toBe(200);
  });

  it("does not treat a cold mount into a live turn as a send", () => {
    act(() => root.render(createElement(Probe, { count: 3, turnStartedAt: 200 })));
    expect(resumeCalls).toBe(0);
  });
});
