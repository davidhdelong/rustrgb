import socket
import struct
import unittest

from capture import EdgeMap, GAMMA, HEIGHT, UdpOutput, WIDTH

REGION = [(10, 10), (309, 20), (300, 225), (20, 220)]


class CaptureTests(unittest.TestCase):
    def test_quad_maps_every_led_and_reverses_direction(self):
        forward = EdgeMap(REGION, 387)
        reverse = EdgeMap(REGION, 387, reverse=True)
        self.assertEqual(list(map(sorted, forward.offsets)), list(map(sorted, reversed(reverse.offsets))))
        uniform = bytes([120, 5, 219]) * (WIDTH * HEIGHT)
        self.assertEqual(forward.sample(uniform), bytes([GAMMA[120], GAMMA[5], GAMMA[219]]) * 387)
        with self.assertRaises(ValueError):
            EdgeMap([REGION[i] for i in (0, 2, 1, 3)], 270)

    def test_udp_uses_one_full_frame_and_a_sequenced_stop(self):
        receiver = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        with receiver:
            receiver.bind(("127.0.0.1", 0))
            receiver.settimeout(1)
            sender = UdpOutput(*receiver.getsockname(), EdgeMap(REGION, 387))
            try:
                sender.send(bytes([255, 0, 0]) * (WIDTH * HEIGHT))
                frame = receiver.recv(1500)
                self.assertEqual(len(frame), 1173)
                magic, session, sequence = struct.unpack("!4sII", frame[:12])
                self.assertEqual((magic, sequence), (b"RGB1", 1))
                self.assertEqual(frame[12:], bytes([255, 0, 0]) * 387)
            finally:
                sender.close()
            self.assertEqual(struct.unpack("!4sII", receiver.recv(1500)), (magic, session, 2))


if __name__ == "__main__":
    unittest.main()
