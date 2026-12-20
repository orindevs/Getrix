import { test } from "node:test";
import assert from "node:assert/strict";
import { isYouTubeNonVideoPage, isYouTubeVideoPage } from "../src/shared/youtube";

test("youtube button only on video pages", () => {
  for (const u of [
    "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
    "https://www.youtube.com/shorts/abc123XYZ_-",
    "https://www.youtube.com/live/abc123XYZ_-",
    "https://youtu.be/dQw4w9WgXcQ",
    "https://m.youtube.com/watch?v=x&list=PL1",
    "https://music.youtube.com/watch?v=x",
  ]) assert.equal(isYouTubeVideoPage(u), true, u);
  for (const u of [
    "https://www.youtube.com/",
    "https://www.youtube.com/results?search_query=x",
    "https://www.youtube.com/@channel",
    "https://www.youtube.com/playlist?list=PL1",
    "https://www.youtube.com/watch",
    "https://www.youtube.com/feed/subscriptions",
    "https://vimeo.com/123",
  ]) {
    assert.equal(isYouTubeVideoPage(u), false, u);
  }
  assert.equal(isYouTubeNonVideoPage("https://www.youtube.com/"), true);
  assert.equal(isYouTubeNonVideoPage("https://vimeo.com/123"), false);
});
