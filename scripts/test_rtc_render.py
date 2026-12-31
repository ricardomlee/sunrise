"""Offline checks for frame labels and sign conventions. No browser required."""
import unittest

from rtc_render import marker, read_id, summarize


def band(left, right):
    # Expand both marker rows just as the synthetic source does.
    a, b = marker(left), marker(right)
    return bytearray(b"".join(
        b"".join(bytes([v]) * 16 for v in a[i:i+10] + b[i:i+10]) * 9
        for i in (0, 10)
    ))


class RenderTests(unittest.TestCase):
    def test_all_ids_both_sides(self):
        for n in range(256):
            row = band(n, 255 - n)
            self.assertEqual(read_id(row, 0), n)
            self.assertEqual(read_id(row, 160), 255 - n)

    def test_corruption_is_not_a_tie(self):
        buffer = band(0, 128)
        buffer[4 * 320 + 24] = 255
        self.assertIsNone(read_id(buffer, 0))
        self.assertIsNone(read_id(bytes(len(buffer)), 160))
        bad = summarize([(None, 1), (21, 48), (17, None)], False)
        self.assertEqual(bad["valid"], 0)
        self.assertNotIn("mean_frames", bad)

    def test_wrap_and_swapped_order(self):
        pairs = [(255, 0), (1, 2), (87, 87), (0, 255), (26, 80)]
        result = summarize(pairs, False)
        self.assertEqual(result, summarize([(b, a) for a, b in pairs], True))
        self.assertEqual(result["valid"], 4)
        self.assertEqual(result["canvas_newer"], 2)
        self.assertEqual(result["video_newer"], 1)
        self.assertEqual(result["same"], 1)
        self.assertEqual(result["mean_frames"], .25)


if __name__ == "__main__":
    unittest.main()
