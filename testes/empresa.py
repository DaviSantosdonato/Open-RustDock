# Uma empresa de mentira para o empresa.sh: um login OpenID e um LDAP.
#   python3 empresa.py oidc PORTA          python3 empresa.py ldap PORTA CERTIFICADO CHAVE [starttls]
import base64, http.server, json, socketserver, ssl, sys, time, urllib.parse

def oidc(porta):
    eu = f"http://localhost:{porta}"; estado = {"pessoa": None, "troca": {}, "pedidos": 0}
    b64 = lambda d: base64.urlsafe_b64encode(json.dumps(d).encode()).decode().rstrip("=")
    class H(http.server.BaseHTTPRequestHandler):
        def log_message(self, *a): pass
        def manda(self, codigo, v):
            b = json.dumps(v).encode(); self.send_response(codigo); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
        def do_GET(self):
            if self.path == "/.well-known/openid-configuration":
                return self.manda(200, {"issuer": estado["troca"].get("emissor", eu), "token_endpoint": eu + "/token", "device_authorization_endpoint": eu + "/device", "userinfo_endpoint": eu + "/eu"})
            if self.path == "/eu":
                return self.manda(200, {"sub": estado["troca"].get("sub_eu", estado["pessoa"]["sub"]), "groups": estado["pessoa"]["groups"]})
            self.manda(404, {})
        def do_POST(self):
            corpo = self.rfile.read(int(self.headers["Content-Length"])).decode()
            if self.path == "/muda":  # o teste diz quem digitou o código
                estado.update(json.loads(corpo)); return self.manda(200, {})
            f = dict(urllib.parse.parse_qsl(corpo))
            if self.headers.get("Authorization") != "Basic " + base64.b64encode(b"app:segredo-app").decode(): return self.manda(401, {"error": "invalid_client"})
            if self.path == "/device": estado["pedidos"] = 0; return self.manda(200, {"device_code": "D1", "user_code": "ABCD-EFGH", "verification_uri": eu + "/codigo", "interval": 1, "expires_in": 60})
            estado["pedidos"] += 1
            if f.get("device_code") != "D1": return self.manda(400, {"error": "invalid_grant"})
            if estado["pessoa"] is None or estado["pedidos"] < 2: return self.manda(400, {"error": "authorization_pending"})
            p = estado["pessoa"]
            if p == "negou": return self.manda(400, {"error": "access_denied"})
            c = {"iss": eu, "aud": "app", "exp": time.time() + 60, "sub": p["sub"], "preferred_username": p["nome"]}; c.update(estado["troca"].get("token", {}))
            self.manda(200, {"access_token": "A", "id_token": b64({"alg": "none"}) + "." + b64(c) + ".x"})
    http.server.ThreadingHTTPServer(("127.0.0.1", porta), H).serve_forever()

def ldap(porta, cert, chave, starttls):
    gente = {"uid=ana,ou=gente,dc=x": ("Ana", "senha-ana", ["cn=ti,ou=grupos,dc=x"]), "uid=beto,ou=gente,dc=x": ("beto", "senha-beto", []), "uid=rui,ou=gente,dc=x": ("rui", "senha-rui", []),
             "uid=dois,ou=a,dc=x": ("dois", "x1", ["cn=ti,ou=grupos,dc=x"]), "uid=dois,ou=b,dc=x": ("dois", "x2", ["cn=ti,ou=grupos,dc=x"])}
    grupos = {"cn=vendas,ou=grupos,dc=x": ["uid=beto,ou=gente,dc=x"]}
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); ctx.load_cert_chain(cert, chave)
    t = lambda tag, b: bytes([tag, 0x84]) + len(b).to_bytes(4, "big") + b  # tamanhos compridos, como no Active Directory
    s = lambda x: t(4, x.encode())
    def pedacos(b):
        out = []; i = 0
        while i < len(b):
            tag, n = b[i], b[i + 1]; i += 2
            if n & 0x80: k = n & 0x7f; n = int.from_bytes(b[i:i + k], "big"); i += k
            out.append((tag, b[i:i + n])); i += n
        return out
    fim = lambda tag, cod, txt="": t(tag, t(10, bytes([cod])) + s("") + s(txt))
    class H(socketserver.BaseRequestHandler):
        def handle(self):
            c = self.request; quem = None; seguro = not starttls
            if seguro:
                try: c = ctx.wrap_socket(c, server_side=True)
                except (ssl.SSLError, OSError): return
            def le(n):
                b = b""
                while len(b) < n:
                    p = c.recv(n - len(b))
                    if not p: raise EOFError
                    b += p
                return b
            try:
                while True:
                    h = le(2); n = h[1]
                    if n & 0x80: n = int.from_bytes(le(n & 0x7f), "big")
                    (_, i), (tag, op) = pedacos(le(n))[:2]; manda = lambda o: c.sendall(t(0x30, t(2, i) + o))
                    if tag == 0x77:
                        manda(fim(0x78, 0))
                        try: c = ctx.wrap_socket(c, server_side=True); seguro = True
                        except (ssl.SSLError, OSError): return
                    elif tag == 0x60:
                        _, dn, senha = [p[1].decode() for p in pedacos(op)]
                        if not seguro: print("SENHA SEM CRIPTOGRAFIA", flush=True)
                        ok = senha == "" or (dn == "cn=consulta" and senha == "s3") or (dn in gente and gente[dn][1] == senha)
                        quem = dn if ok else None; manda(fim(0x61, 0 if ok else 49, "" if ok else "invalid"))
                    elif tag == 0x63:
                        p = pedacos(op)
                        if quem != "cn=consulta": manda(fim(0x65, 50, "sem permissao")); continue
                        def eq(f): k, v = pedacos(f[1]); return k[1].decode().lower(), v[1].decode()
                        regras = [eq(f) for f in (pedacos(p[6][1]) if p[6][0] == 0xa1 else [p[6]])]
                        achou = [(dn, "uid", g[0], g[2]) for dn, g in gente.items() if ("uid", g[0].lower()) in [(k, v.strip().lower()) for k, v in regras]]
                        achou += [(dn, "cn", dn, []) for dn, m in grupos.items() if any(k == "member" and v in m for k, v in regras)]
                        for dn, campo, nome, de in achou:
                            manda(t(0x64, s(dn) + t(0x30, t(0x30, s(campo) + t(0x31, s(nome))) + (t(0x30, s("memberOf") + t(0x31, b"".join(map(s, de)))) if de else b""))))
                        manda(t(0x73, s("ldap://outro/"))); manda(fim(0x65, 0))
                    else: return
            except (EOFError, OSError): pass
    class S(socketserver.ThreadingTCPServer): allow_reuse_address = True; daemon_threads = True
    S(("127.0.0.1", porta), H).serve_forever()

if sys.argv[1] == "oidc": oidc(int(sys.argv[2]))
else: ldap(int(sys.argv[2]), sys.argv[3], sys.argv[4], len(sys.argv) > 5)
