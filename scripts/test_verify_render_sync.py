"""Unit tests for scripts/verify_render_sync.py pure helpers (no ffmpeg needed).

Run: python scripts/test_verify_render_sync.py
"""
import os
import sys
import unittest

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import verify_render_sync as vrs


def ramp_raw(packet_count):
    """Distinct positive float32 samples so zero silence stands out and copies are exact."""
    return np.arange(1, packet_count * vrs.AAC_FRAME_SAMPLES + 1, dtype=np.float32)


class TestBuildCutReference(unittest.TestCase):
    def test_initial_sub15ms_packet_gap_does_not_collapse(self):
        # Packet 0 ends at 1024, packet 1 starts at 1534: a 510-sample (< 15 ms) gap.
        packets = 20
        gap = 510
        pts = [0] + [n * vrs.AAC_FRAME_SAMPLES + gap for n in range(1, packets)]
        raw = ramp_raw(packets)
        t = 5000
        length = 3000

        ref = vrs.build_cut_reference(raw, pts, t, length)

        np.testing.assert_array_equal(ref, raw[t - gap:t - gap + length])
        # Collapsing the initial 510-sample gap (old full-source aresample reference) would
        # shift the reference by +gap and fail this exact slice.
        self.assertFalse(np.array_equal(ref, raw[t:t + length]))

    def test_cut_start_inside_sub15ms_gap_keeps_leading_silence(self):
        # Gap 1024..1324 is only 300 samples (< 720), but a cut starting in it must still
        # begin with ideal PTS-timeline silence; the renderer drops that leading gap.
        pts = [0, 1324, 2348, 3372, 4396]
        raw = ramp_raw(5)
        t = 1100
        length = 2000
        lead = 1324 - t

        ref = vrs.build_cut_reference(raw, pts, t, length)

        expected = np.zeros(length, dtype=np.float32)
        expected[lead:] = raw[vrs.AAC_FRAME_SAMPLES:vrs.AAC_FRAME_SAMPLES + length - lead]
        np.testing.assert_array_equal(ref, expected)

    def test_small_internal_gap_ignored_and_hard_gap_pads_to_absolute_pts(self):
        # gap_extra before packet 2 = 2148 - (1024 + 1024) = 100 (< 720): ignored, but it
        # leaves emitted speech 100 samples ahead of the absolute PTS timeline.
        # Before packet 4 the local gap_extra is 720, yet pos=4096 and desired=P[4]-T=4916,
        # so diff=820 >= 720 pads 820 zeros; packet 4 starts at absolute desired 4916.
        pts = [0, 1024, 2148, 3172, 4916]
        raw = ramp_raw(5)

        ref = vrs.build_cut_reference(raw, pts, 0, 5 * 1024 + 820)

        expected = np.concatenate([
            raw[:4 * 1024],
            np.zeros(820, dtype=np.float32),
            raw[4 * 1024:],
        ])
        self.assertEqual(len(expected), 5940)
        np.testing.assert_array_equal(ref, expected)
        # Old cursor+local-gap behavior would have resumed packet 4 at 4096 + 720 = 4816.
        self.assertEqual(int(np.nonzero(ref)[0][4096]), 4916)

    def test_local_hard_gap_without_drift_matches_previous_behavior(self):
        # No ignored jitter before the gap: diff equals local gap_extra (900).
        pts = [0, 1024, 2048, 3972, 4996]  # 3972 - (2048 + 1024) = 900
        raw = ramp_raw(5)

        ref = vrs.build_cut_reference(raw, pts, 0, 3072 + 900 + 2048)

        expected = np.concatenate([
            raw[:3072],
            np.zeros(900, dtype=np.float32),
            raw[3072:],
        ])
        np.testing.assert_array_equal(ref, expected)

    def test_hard_gap_and_trim_thresholds_are_exactly_720_samples(self):
        for gap, silence in ((719, 0), (720, 720), (721, 721)):
            with self.subTest(kind="pad", gap=gap):
                pts = [0, 1024 + gap]
                raw = ramp_raw(2)
                ref = vrs.build_cut_reference(raw, pts, 0, 2048 + silence)
                expected = np.concatenate([
                    raw[:1024],
                    np.zeros(silence, dtype=np.float32),
                    raw[1024:2048],
                ])
                np.testing.assert_array_equal(ref, expected)
        for gap, trimmed in ((719, 0), (720, 720), (721, 721)):
            with self.subTest(kind="trim", gap=gap):
                # T=0 anchors packet 0 at output 0..1024; packet 1 PTS is 1024 - gap, so
                # desired - pos = -gap. Only <= -720 triggers hard trimming.
                pts = [0, 1024 - gap]
                raw = ramp_raw(2)
                ref = vrs.build_cut_reference(raw, pts, 0, 2048 - trimmed)
                expected = np.concatenate([
                    raw[:1024],
                    raw[1024 + trimmed:2048],
                ])
                np.testing.assert_array_equal(ref, expected)

    def test_accumulated_positive_jitter_drift_resyncs_at_hard_gap(self):
        # VFR cut 2 regression (03.43.48.13, T=960000): small sub-15 ms packet gaps are
        # ignored locally, accumulating +210 samples before a hard gap. Hard padding must
        # start the next packet at absolute desired = P[m]-T, not cursor + local gap.
        pts = [0, 1124, 2208, 3282, 5206, 6230]
        # local gap_extras: 100, 60, 50 (all ignored; total drift +210), then 900 (hard).
        raw = ramp_raw(len(pts))
        t = 250
        length = 7004

        ref = vrs.build_cut_reference(raw, pts, t, length)

        expected = np.concatenate([
            raw[250:4096],                    # anchor packet 0 remainder + packets 1..3
            np.zeros(1110, dtype=np.float32),  # local 900 + 210 accumulated drift
            raw[4096:6144],                   # packets 4..5 after hard padding
        ])
        self.assertEqual(len(expected), length)
        np.testing.assert_array_equal(ref, expected)
        # Packet 4 (P[4]-T = 5206 - 250 = 4956) starts at absolute desired, not 3846+900.
        self.assertEqual(int(np.nonzero(ref[3846:])[0][0]) + 3846, 4956)
        self.assertEqual(int(np.count_nonzero(ref[3846:4956])), 0)
        np.testing.assert_array_equal(ref[4956:5980], raw[4096:5120])
        np.testing.assert_array_equal(ref[5980:7004], raw[5120:6144])

    def test_accumulated_negative_jitter_drift_hard_trims_to_absolute_pts(self):
        # Packets 1..5 each overlap PTS by 224: diffs -224, -448, -672 stay in the
        # contiguous jitter band, then packet 5 diff = -896 <= -720 triggers hard trimming
        # of 896 head samples so packet 5's tail and packet 6 realign to absolute PTS.
        pts = [0, 1024, 1824, 2624, 3424, 4224, 5248]
        raw = ramp_raw(7)

        ref = vrs.build_cut_reference(raw, pts, 0, 6272)

        expected = np.concatenate([
            raw[:5 * 1024],          # packets 0..4 appended contiguously
            raw[5 * 1024 + 896:6 * 1024],  # packet 5 after skipping 896 (128 samples)
            raw[6 * 1024:7 * 1024],  # packet 6, PTS 5248 = output 5248
        ])
        self.assertEqual(len(expected), 6272)
        np.testing.assert_array_equal(ref, expected)
        self.assertEqual(ref[5120], raw[5 * 1024 + 896])

        # A full-packet trim: diff -1024 drops packet 2 entirely, pos unchanged, and
        # packet 3 (desired 2048) still lands on absolute PTS.
        pts_drop = [0, 1024, 1024, 2048]
        raw_drop = ramp_raw(4)
        dropped = vrs.build_cut_reference(raw_drop, pts_drop, 0, 3072)
        expected_drop = np.concatenate([raw_drop[:2048], raw_drop[3072:4096]])
        np.testing.assert_array_equal(dropped, expected_drop)
        self.assertFalse(np.array_equal(dropped, raw_drop[:3072]))

    def test_cut_start_inside_gap_gives_leading_silence_then_next_packet(self):
        # Packet 0 ends at 1024; packet 1 starts at 2524 (1500-sample gap). T=2000 is in it.
        pts = [0, 2524, 3548, 4572, 5596]
        raw = ramp_raw(5)
        t = 2000
        length = 3000
        lead = 2524 - t

        ref = vrs.build_cut_reference(raw, pts, t, length)

        expected = np.zeros(length, dtype=np.float32)
        expected[lead:] = raw[1024:1024 + length - lead]
        np.testing.assert_array_equal(ref, expected)

    def test_cut_start_inside_overlapping_packets_anchors_at_latest_packet(self):
        # Packets overlap by 230 samples (PTS step 794 < 1024). At T=1000 both packet 0
        # (0..1024) and packet 1 (794..1818) cover T; anchor must be latest packet n=1 at
        # offset 206, then follow decoded packet order contiguously (negative gap ignored).
        packets = 8
        pts = [794 * i for i in range(packets)]
        raw = ramp_raw(packets)
        t = 1000
        length = 3500
        anchor_raw = vrs.AAC_FRAME_SAMPLES + (t - pts[1])  # 1230

        ref = vrs.build_cut_reference(raw, pts, t, length)

        np.testing.assert_array_equal(ref, raw[anchor_raw:anchor_raw + length])
        self.assertFalse(np.array_equal(ref, raw[t:t + length]))

    def test_vfr_source_multiple_hard_gaps_after_cut_start(self):
        # First packets' PTS mirror the VFR clip 03.43.48.13 (sub-15 ms jitter), followed by
        # several hard gaps like the real source's later dropped-audio gaps. Hard gaps pad
        # to absolute P[m]-T, absorbing jitter drift accumulated before each gap.
        pts = [0, 1158, 1930, 2969, 3981, 5021, 6285]
        pts.append(pts[-1] + 1024 + 900)   # packet 7: local gap_extra 900
        pts.append(pts[-1] + 1024 + 100)   # packet 8: local gap_extra 100 (ignored)
        pts.append(pts[-1] + 1024 + 2400)  # packet 9: local gap_extra 2400
        pts.append(pts[-1] + 1024 + 720)   # packet 10: local gap_extra 720 (threshold)
        pts.append(pts[-1] + 1024)         # packet 11: local gap_extra 0
        raw = ramp_raw(len(pts))
        t = 3000  # inside packet 3: P[3] = 2969, offset 31 -> raw index 3103

        ref = vrs.build_cut_reference(raw, pts, t, 13549)

        expected = np.concatenate([
            raw[3103:4096],                      # packet 3 remainder (993 samples)
            raw[4096:7168],                      # packets 4-6: diffs -12, +4, +244 ignored
            np.zeros(1144, dtype=np.float32),    # pad to P[7]-T=5209 (900 local + 244 drift)
            raw[7168:9216],                      # packets 7-8: diff +100 ignored
            np.zeros(2500, dtype=np.float32),    # pad to P[9]-T=9757 (2400 local + 100 drift)
            raw[9216:10240],                     # packet 9
            np.zeros(720, dtype=np.float32),     # pad to P[10]-T=11501 (exact 720 boundary)
            raw[10240:12288],                    # packets 10-11: diff 0
        ])
        self.assertEqual(len(expected), 13549)
        np.testing.assert_array_equal(ref, expected)

    def test_truncates_to_cut_length_and_zero_pads_after_packets_end(self):
        raw = ramp_raw(4)
        pts = [0, 1024, 2048, 3072]

        short = vrs.build_cut_reference(raw, pts, 1000, 1000)
        np.testing.assert_array_equal(short, raw[1000:2000])

        padded = vrs.build_cut_reference(raw, pts, 1000, 5000)
        expected = np.zeros(5000, dtype=np.float32)
        expected[:4096 - 1000] = raw[1000:4096]
        np.testing.assert_array_equal(padded, expected)

        after_end = vrs.build_cut_reference(raw, [0, 1024], 4096, 128)
        np.testing.assert_array_equal(after_end, np.zeros(128, dtype=np.float32))

    def test_cut_start_before_first_packet_and_empty_pts(self):
        raw = ramp_raw(2)
        pts = [2000, 3024]

        before_first = vrs.build_cut_reference(raw, pts, 1500, 1000)
        expected = np.zeros(1000, dtype=np.float32)
        expected[500:] = raw[:500]
        np.testing.assert_array_equal(before_first, expected)

        empty = vrs.build_cut_reference(raw, [], 0, 64)
        np.testing.assert_array_equal(empty, np.zeros(64, dtype=np.float32))


class TestDefaultCuts(unittest.TestCase):
    @staticmethod
    def make_cuts(count, vfr=()):
        vfr = set(vfr)
        return [{"number": i, "is_vfr": i in vfr, "path": f"src{i}.mp4"}
                for i in range(1, count + 1)]

    def test_default_chunk_sizes_are_production_sizes(self):
        self.assertEqual(tuple(vrs.DEFAULT_CHUNK_SIZES), (2, 3, 4, 6))
        self.assertFalse(hasattr(vrs, "DEFAULT_CHUNK_SIZE"))

    def test_default_includes_both_sides_of_every_production_boundary(self):
        cuts = self.make_cuts(25, (7, 19))
        numbers = [c["number"] for c in vrs.select_default_cuts(cuts)]
        self.assertIn(1, numbers)
        self.assertIn(25, numbers)
        for vfr in (7, 19):
            self.assertIn(vfr, numbers)
        for size in (2, 3, 4, 6):
            for boundary in range(size, len(cuts), size):
                with self.subTest(size=size, boundary=boundary):
                    self.assertIn(boundary, numbers)
                    self.assertIn(boundary + 1, numbers)

    def test_default_matches_explicit_production_override_and_order(self):
        cuts = self.make_cuts(25, (7, 19))
        selected = vrs.select_default_cuts(cuts)
        self.assertEqual(selected,
                         vrs.select_default_cuts(cuts, chunk_sizes=(2, 3, 4, 6)))
        # Chunk size 2 plus first/last covers every cut; verify project order and dedupe.
        self.assertEqual([c["number"] for c in selected], list(range(1, 26)))
        selected_ids = [id(c) for c in selected]
        project_ids = [id(c) for c in cuts if id(c) in set(selected_ids)]
        self.assertEqual(selected_ids, project_ids)
        self.assertEqual(len(selected_ids), len(set(selected_ids)))

    def test_explicit_chunk_sizes_override(self):
        cuts = self.make_cuts(14)
        cases = [
            ((6,), [1, 6, 7, 12, 13, 14]),
            ((4,), [1, 4, 5, 8, 9, 12, 13, 14]),
            ((3,), [1, 3, 4, 6, 7, 9, 10, 12, 13, 14]),
            ((2,), list(range(1, 15))),
            ((5,), [1, 5, 6, 10, 11, 14]),
            ((12,), [1, 12, 13, 14]),
            ((2, 3, 4, 6), list(range(1, 15))),
        ]
        for chunk_sizes, expected in cases:
            with self.subTest(chunk_sizes=chunk_sizes):
                selected = vrs.select_default_cuts(cuts, chunk_sizes=chunk_sizes)
                self.assertEqual([c["number"] for c in selected], expected)

    def test_explicit_override_keeps_vfr_and_endpoints(self):
        cuts = self.make_cuts(12, (5,))
        self.assertEqual([c["number"] for c in vrs.select_default_cuts(cuts, chunk_sizes=(6,))],
                         [1, 5, 6, 7, 12])

    def test_invalid_chunk_sizes(self):
        cuts = self.make_cuts(12)
        for chunk_sizes in ((), (0,), (6, -2)):
            with self.subTest(chunk_sizes=chunk_sizes):
                with self.assertRaises(ValueError):
                    vrs.select_default_cuts(cuts, chunk_sizes=chunk_sizes)

    def test_empty_and_single_cut(self):
        self.assertEqual(vrs.select_default_cuts([]), [])
        cuts = self.make_cuts(1)
        self.assertEqual(vrs.select_default_cuts(cuts), cuts)

    def test_parse_args_all_cuts_flag(self):
        args = vrs.parse_args(["project.json", "montage.mp4"])
        self.assertFalse(args.all_cuts)
        args = vrs.parse_args(["project.json", "montage.mp4", "--all-cuts"])
        self.assertTrue(args.all_cuts)


class TestMatchWindowSign(unittest.TestCase):
    def test_montage_late_by_240_samples_is_plus_5ms(self):
        rng = np.random.default_rng(20261230)
        ref = rng.standard_normal(40000).astype(np.float32)
        delay = 240
        montage = np.concatenate([np.zeros(delay, dtype=np.float32), ref])

        corr, lag, offset_ms = vrs.match_window(montage, ref, 0, 0)

        self.assertEqual(lag, -delay)
        self.assertAlmostEqual(offset_ms, 5.0, places=9)
        self.assertGreater(offset_ms, 0.0)
        self.assertAlmostEqual(corr, 1.0, places=5)

    def test_montage_early_by_240_samples_is_minus_5ms(self):
        rng = np.random.default_rng(20261230)
        ref = rng.standard_normal(40000).astype(np.float32)
        delay = 240
        montage = ref[delay:]

        corr, lag, offset_ms = vrs.match_window(montage, ref, 0, 0)

        self.assertEqual(lag, delay)
        self.assertAlmostEqual(offset_ms, -5.0, places=9)
        self.assertLess(offset_ms, 0.0)
        self.assertAlmostEqual(corr, 1.0, places=5)


if __name__ == "__main__":
    unittest.main(verbosity=2)
