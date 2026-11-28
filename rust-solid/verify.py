"""Check the deployed WLED Solid's WLED JSON and Alexa Hue interfaces."""

import argparse
import ipaddress
import json
import socket
import sys
import time
import urllib.error
import urllib.request
import xml.etree.ElementTree as ET


GROUP = "239.255.255.250"
TARGET = "urn:schemas-upnp-org:device:Basic:1"
PROBE = (
    f'M-SEARCH * HTTP/1.1\r\nHOST: {GROUP}:1900\r\nMAN: "ssdp:discover"\r\n'
    f'MX: 1\r\nST: {TARGET}\r\n\r\n'
).encode()
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def require(condition, message):
    if not condition:
        raise ValueError(message)


def request(ip, path, method="GET", body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(
        f"http://{ip}{path}", data=data, method=method,
        headers={"Content-Type": "application/json"} if data is not None else {},
    )
    with HTTP.open(req, timeout=5) as response:
        return response.read()


def read_json(ip, path, method="GET", body=None):
    return json.loads(request(ip, path, method, body))


def discover(ip):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
        route.connect((ip, 1900))
        interface = route.getsockname()[0]
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind((interface, 0))
        sock.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(interface))
        for _ in range(3):
            sock.sendto(PROBE, (GROUP, 1900))
            deadline = time.monotonic() + 2
            while (remaining := deadline - time.monotonic()) > 0:
                sock.settimeout(remaining)
                try:
                    data, peer = sock.recvfrom(2048)
                except TimeoutError:
                    break
                if peer[0] != ip:
                    continue
                status, *lines = data.decode("ascii", errors="replace").splitlines()
                if not status.startswith("HTTP/1.1 200"):
                    continue
                return {
                    name.lower(): value.strip()
                    for line in lines if ":" in line
                    for name, value in [line.split(":", 1)]
                }
    raise ValueError("No Alexa multicast discovery reply from the controller")


def check(ip, exercise):
    info = read_json(ip, "/json/info")
    require(info.get("ver", "").startswith("rust-solid-"), "Expected WLED Solid firmware")
    require(info["arch"] == "esp32" and info["flash"] == 4, "Wrong ESP32 flash profile")
    leds = info["leds"]
    require(leds["rgbw"], "Wrong LED profile")
    require(read_json(ip, "/json/eff") == ["Solid"], "Expected Solid as the only mode")

    old = read_json(ip, "/json/state")
    mac = info["mac"]
    light_key = str(int(mac[-6:], 16) << 7)
    device = ET.fromstring(request(ip, "/description.xml"))
    udn = device.findtext(".//{*}UDN")
    require(udn == f"uuid:2f402f80-da50-11e1-9b23-{mac}", "Wrong Hue device identity")
    lights_path = "/api/diagnostic/lights"
    lights = read_json(ip, lights_path)
    try:
        settings = read_json(ip, "/json/settings")
        alexa_name = settings["alexa_name"]
        led_count = settings.get("led_count", 270)
        current_limit_ma = settings.get("current_limit_ma", 2000)
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise
        alexa_name = info["name"]
        led_count = 270
        current_limit_ma = 2000
    require(1 <= led_count <= 600 and leds["count"] == led_count, "Wrong LED count")
    require(
        1 <= current_limit_ma <= 4000 and leds["maxpwr"] == current_limit_ma,
        "Wrong current limit",
    )
    require(len(old["seg"]) == 1 and old["seg"][0]["stop"] == led_count, "Wrong segment extent")
    require(lights[light_key]["name"] == alexa_name, "Wrong Alexa light name")
    headers = discover(ip)
    require(headers.get("location") == f"http://{ip}:80/description.xml", "Wrong discovery URL")
    require(
        headers.get("hue-bridgeid") == (mac[:6] + "fffe" + mac[6:]).upper()
        and headers.get("usn") == f"{udn}::{TARGET}",
        "Wrong SSDP bridge identity",
    )
    print(f"WLED Solid, LED profile and Alexa multicast discovery passed at {ip}")

    if not exercise:
        return

    segment = old["seg"][0]
    restore = {
        "on": old["on"], "bri": old["bri"],
        "seg": {"id": 0, "on": segment["on"], "bri": segment["bri"], "col": segment["col"]},
    }
    hue_path = f"{lights_path}/{light_key}/state"
    try:
        update = {"on": True, "bri": 25, "seg": {"id": 0, "on": True, "col": [[0, 0, 0, 255]]}}
        result = read_json(ip, "/json/state", "POST", {**update, "v": True})
        require(result["on"] and result["bri"] == 25, "WLED JSON power or brightness write failed")
        require(result["seg"][0]["col"][0] == [0, 0, 0, 255], "RGBW write failed")
        ack = read_json(ip, hue_path, "PUT", {"on": False})
        require(ack == [{"success": {f"/lights/{light_key}/state/on": False}}], "Hue write failed")
        require(read_json(ip, "/json/state")["on"] is False, "Hue write failed to reach WLED state")
        print("WLED RGBW and Alexa power requests passed")
    finally:
        read_json(ip, "/json/state", "POST", restore)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ip", type=ipaddress.IPv4Address)
    parser.add_argument("--exercise", action="store_true", help="Briefly vary the light and restore its settings")
    args = parser.parse_args()
    try:
        check(str(args.ip), args.exercise)
    except (OSError, ValueError, KeyError, ET.ParseError) as error:
        print(f"Check failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
