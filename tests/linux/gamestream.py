"""The GameStream pairing and launch any Moonlight-compatible host speaks, for tests that treat hosts alike."""
import hashlib, os, pathlib, threading, time
import xml.etree.ElementTree as ET
from datetime import datetime, timedelta, timezone
import requests, urllib3
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.x509.oid import NameOID
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)


class Client:
    def __init__(self, folder, port):
        self.http, self.https = f'http://127.0.0.1:{port}', f'https://127.0.0.1:{port - 5}'
        self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'NVIDIA GameStream Client')]); now = datetime.now(timezone.utc)
        self.cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(self.key.public_key()).serial_number(x509.random_serial_number())
                     .not_valid_before(now - timedelta(days=1)).not_valid_after(now + timedelta(days=30)).sign(self.key, hashes.SHA256()))
        folder = pathlib.Path(folder); folder.mkdir(parents=True, exist_ok=True)
        cert, key = folder / 'client.pem', folder / 'client-key.pem'
        cert.write_bytes(self.cert.public_bytes(serialization.Encoding.PEM))
        key.write_bytes(self.key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
        self.session = requests.Session(); self.session.verify = False; self.session.trust_env = False; self.session.cert = (str(cert), str(key))
        self.uid = os.urandom(8).hex().upper()

    def _pair(self, args):
        r = self.session.get(self.http + '/pair', params={'uniqueid': self.uid, 'devicename': 'bench', 'updateState': '1', **args}, timeout=30)
        root = ET.fromstring(r.text)
        if root.attrib.get('status_code') != '200' or root.findtext('paired') != '1': raise RuntimeError('pairing refused: ' + r.text)
        return root

    def pair(self, enter_pin, pin='1234'):
        """enter_pin(pin) does the owner's part and returns True once the host took the PIN."""
        salt = os.urandom(16); aes = hashlib.sha256(salt + pin.encode()).digest()[:16]
        def ecb(data, encrypt=True):
            c = Cipher(algorithms.AES(aes), modes.ECB()); op = c.encryptor() if encrypt else c.decryptor(); return op.update(data) + op.finalize()
        # The owner enters the PIN beside the handshake: Sunshine answers them only once it is complete.
        done = threading.Event(); failure = []
        def owner():
            try:
                while not done.is_set() and not enter_pin(pin): time.sleep(.1)
            except Exception as e: failure.append(e)
        threading.Thread(target=owner, daemon=True).start()
        try: root = self._pair({'phrase': 'getservercert', 'salt': salt.hex(), 'clientcert': self.cert.public_bytes(serialization.Encoding.PEM).hex()})
        except Exception as e: raise RuntimeError(f'the PIN was not taken: {failure or e!r}') from e
        finally: done.set()
        server = x509.load_pem_x509_certificate(bytes.fromhex(root.findtext('plaincert')))
        challenge = os.urandom(16)
        response = ecb(bytes.fromhex(self._pair({'clientchallenge': ecb(challenge).hex()}).findtext('challengeresponse')), False)
        secret = os.urandom(16); proof = hashlib.sha256(response[32:48] + self.cert.signature + secret).digest()
        server_proof = bytes.fromhex(self._pair({'serverchallengeresp': ecb(proof).hex()}).findtext('pairingsecret'))
        if response[:32] != hashlib.sha256(challenge + server.signature + server_proof[:16]).digest(): raise RuntimeError('the host does not know the PIN')
        server.public_key().verify(server_proof[16:], server_proof[:16], padding.PKCS1v15(), hashes.SHA256())
        self._pair({'clientpairingsecret': (secret + self.key.sign(secret, padding.PKCS1v15(), hashes.SHA256())).hex()})
        self._get('/pair', phrase='pairchallenge', devicename='bench', updateState='1')

    def _get(self, path, **params):
        r = self.session.get(self.https + path, params={'uniqueid': self.uid, **params}, timeout=30)
        root = ET.fromstring(r.text)
        if root.attrib.get('status_code') != '200': raise RuntimeError(f'{path}: {r.text}')
        return root

    def apps(self):
        # Sunshine sometimes closes the first connection after pairing.
        try: return self._apps()
        except requests.ConnectionError: return self._apps()

    def _apps(self): return {a.findtext('AppTitle'): a.findtext('ID') for a in self._get('/applist').findall('App')}
    def info(self): return self._get('/serverinfo')

    def launch(self, app, width, height, fps):
        return self._get('/launch', appid=app, mode=f'{width}x{height}x{fps}', additionalStates='1', sops='0', rikey=bytes(range(16)).hex(), rikeyid='123',
                         localAudioPlayMode='0', surroundAudioInfo='196610', remoteControllersBitmap='0', gcmap='0', corever='1').findtext('sessionUrl0')

    def cancel(self): self._get('/cancel')
