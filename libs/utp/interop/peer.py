"""peer.py make|seed|leech DIRECTORY TORRENT PORT: a libtorrent peer without trackers and DHT.

make writes the torrent of a file; seed offers it from DIRECTORY; leech downloads it there and
prints how long that took.
"""

import sys
import time

import libtorrent as lt

mode, data, torrent, port = sys.argv[1:]
if mode == "make":
    files = lt.file_storage()
    lt.add_files(files, data)
    made = lt.create_torrent(files, 1 << 18, lt.create_torrent.v1_only)
    lt.set_piece_hashes(made, ".")
    with open(torrent, "wb") as out:
        out.write(lt.bencode(made.generate()))
    sys.exit()
session = lt.session(
    {
        "listen_interfaces": f"0.0.0.0:{port}",
        "enable_dht": False,
        "enable_lsd": False,
        "enable_upnp": False,
        "enable_natpmp": False,
        "allow_multiple_connections_per_ip": True,
        "alert_mask": lt.alert.category_t.error_notification | lt.alert.category_t.peer_notification,
    }
)
params = lt.add_torrent_params()
params.ti = lt.torrent_info(torrent)
params.save_path = data
handle = session.add_torrent(params)
print("ready", flush=True)
start = None
while True:
    time.sleep(0.2)
    status = handle.status()
    if start is None and status.total_payload_download:
        start = time.time()
    for alert in session.pop_alerts():
        print(type(alert).__name__, alert.message(), file=sys.stderr, flush=True)
    if mode == "leech" and status.is_seeding:
        break
print(f"leech: complete, {status.total_wanted_done} bytes in {time.time() - start:.1f} s", flush=True)
