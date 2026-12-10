# Records of Processing Activities (GDPR Article 30)

**Status:** Draft v0.2 (2026-12-10) — pending final legal review and pre-release engineering gates.
**Operator (Natural Person — Free Pre-1.0 Beta):** Robert-Andrei Popa
**Correspondence Address:** Strada Ion Tuculescu, Craiova, Dolj, 200746, Romania
**Contact (General, Privacy, Security):** support@contestkeeper.com
**Data Protection Officer (DPO):** None appointed at pre-1.0 beta scale (not currently required under GDPR Art. 37(1); re-evaluated upon scale-up or SRL incorporation). Privacy requests are handled via support@contestkeeper.com within one month (GDPR Art. 12(3)).
**Production Cloud Region:** Microsoft Azure — Sweden Central (EEA); Azure Communication Services data location — Europe.
**Published OS Image:** Keeper OS (Debian-based public release; Ubuntu/Mint builds restricted to private internal development only).

---

## Record A — Processing as Data Controller (GDPR Art. 30(1))

Robert-Andrei Popa acts as an independent Data Controller for operating the Contest Keeper website, managing organiser and judge Hub accounts, securing the platform, and handling support or legal inquiries.

| Field | Details |
|---|---|
| **Purposes of processing** | 1. Registering, authenticating, approving, and managing organiser and judge Hub accounts (18+ only).<br>2. Providing transactional email notifications (invitations, account confirmation, security alerts).<br>3. Securing the Hub and website (rate limiting, DDoS/bot protection, authentication logs, platform admin audit logs).<br>4. Receiving and answering support, privacy, and abuse requests via support@contestkeeper.com.<br>5. Recording Terms of Service and DPA acceptance versions, languages, and timestamps. |
| **Lawful bases (GDPR Art. 6)** | - **Art. 6(1)(b) (Contract):** Hub account operation, invitations, and transactional emails requested by the user.<br>- **Art. 6(1)(f) (Legitimate interest):** Platform security, abuse prevention, website delivery via Cloudflare, and support handling.<br>- **Art. 6(1)(c) (Legal obligation):** Handling GDPR rights requests, breach notifications, and statutory records. |
| **Categories of data subjects** | Organiser staff, contest judges/proctors (18+), website visitors, and individuals contacting support@contestkeeper.com. |
| **Categories of personal data** | Account name, email address, organisation membership/role, authentication tokens/TOTP status, IP addresses and HTTP request metadata (website/Cloudflare and Hub logs), language and UI preference keys (`localStorage`), ToS/DPA acceptance records, and email correspondence. |
| **Recipients & processors** | - **Microsoft Azure**: Container Apps, Cosmos DB, Key Vault, Log Analytics, Communication Services (Sweden Central / Europe).<br>- **Cloudflare, Inc.:** Website proxy/CDN/Worker fronting `contestkeeper.com`.<br>- **GitHub:** Plain external repository hyperlink only (no automated browser API calls).<br>- No sale of data; no advertising or third-party tracking cookies. |
| **Transfers outside the EEA** | Primary Hub hosting is within the EEA (Sweden Central / Europe, Microsoft EU Data Boundary). Ancillary transfers (e.g., global security operations or Cloudflare edge routing) are governed by the EU-US Data Privacy Framework (DPF) and EU Standard Contractual Clauses (2021/914) incorporated into the Microsoft Products and Services DPA (Nov 2026) and Cloudflare Customer DPA (v6.4, Apr 2026). |
| **Retention periods** | - **Active Hub accounts:** Kept while the account/organisation remains active; deleted upon a user or organisation deletion request sent to support@contestkeeper.com.<br>- **Unapproved / unconfirmed pending accounts:** Deleted on request; automatic expiry after 30 days is planned and not yet in place.<br>- **Azure Log Analytics & Key Vault audit logs:** 30 days.<br>- **Cosmos DB backups:** 7 days.<br>- **Support & privacy emails:** Up to 3 years from ticket closure (for accountability and legal claims).<br>- **ToS/DPA acceptance logs:** Duration of account plus 3 years (Romanian general limitation period). |

---

## Record B — Processing as Data Processor (GDPR Art. 30(2))

Robert-Andrei Popa acts as a Data Processor on behalf of each Contest Organiser (school, olympiad committee, club, or company), which acts as Data Controller and determines contest rules, legal basis, participant notices, written HTTPS monitoring consent, and retention duration.

| Field | Details |
|---|---|
| **Controllers** | Each registered Contest Organiser that has accepted the Contest Keeper Terms of Service and Art. 28 DPA. (Controller identity and contact details are recorded per organisation in the Hub.) |
| **Categories of processing** | Hosting the Hub, issuing and authenticating per-stick credentials, receiving encrypted screen recordings/screenshots/alert pictures, logging HTTP/HTTPS proxy requests and judge submissions, recording deterministic technical integrity signals (boot, heartbeat, hardware/network/window flags, self-tests), storing organiser notes, providing organiser viewing/export tools, and executing scheduled or requested erasure. |
| **Data subjects** | Contestants (including minors) participating in supervised, in-person contests; organiser staff/judges interacting with contest records. |
| **Categories of personal data** | - Stick identity, team name/contestant identifier, optional bound judge handle, judge submission records.<br>- Screen recordings, screenshots, and alert pictures.<br>- Visited websites / HTTP and HTTPS proxy logs (configured to exclude passwords, auth headers, and session cookies; accidental capture on screen remains possible if contestants ignore warnings).<br>- Technical integrity events (boot, heartbeat, hardware/network/window flags, SSID, hashed BSSID, self-tests) and organiser notes.<br>- **Device inventory and history:** for the laptop the stick runs on, each connected USB, Thunderbolt, PCI, storage, network, Bluetooth, input and display device (bus, class, vendor:product ID, device name, allowed or blocked state, report time). Serial numbers and MAC addresses are sent only as salted SHA-256 hashes, never raw. The Hub keeps the latest inventory and a timestamped history of changes, and when the organiser has set a data recipient, the stick also keeps the changes in its encrypted evidence log.<br>- **No AI/ML profiling:** All integrity flags are purely deterministic rule checks surfaced for human jury review. |
| **Sub-processors** | **Microsoft Azure** (Sweden Central; Communication Services data location: Europe): Container Apps, Cosmos DB, Blob Storage, Service Bus, Key Vault, Log Analytics, Communication Services. (Microsoft Products and Services DPA, Nov 2026: EU-US DPF + 2021 SCCs + EU Data Boundary.) |
| **Processor staff access** | Strictly limited to authorised Contest Keeper technical staff bound by written confidentiality obligations, solely upon an organiser support request or to investigate a verified security incident. Staff and organiser sign-in uses TOTP two-factor authentication, and access to recordings is recorded in an append-only audit log. |
| **Retention & erasure** | - **Active Hub contest data** (events, recordings, screenshots, participant reads, judge submissions, device config `hw`/`cfg`, device inventory and history, organiser notes, self-tests, stick secrets, evidence logs, archived sticks): Recordings are deleted automatically after a configured retention period of up to **365 days** (default **30 days**); other contest data is erased on organiser request while automated erasure coverage is extended.<br>- **Azure Service Bus queue & dead-letter queue:** Maximum 14 days in queue; dead-letter messages are deleted automatically by the Hub once 30 days old (checked hourly).<br>- **Post-deletion backups:** Cosmos DB backups expire permanently after **7 days**; Blob Storage soft-deleted objects expire permanently after **14 days** (isolated and inaccessible during that window).<br>- **On-stick data:** Encrypted recordings pruned per `retention_days`; local proxy/event logs held in volatile RAM (`tmpfs`) or wiped on team reset.<br>- **Deletion audit log:** Retains anonymized counts and timestamps only (no personal content). |

---

## Technical and Organisational Security Measures (GDPR Art. 32)

### Currently Implemented
- **Encryption in transit:** TLS 1.2+ enforced on Azure storage endpoints.
- **Encryption at rest:** Azure platform encryption with Hub data keys wrapped via Azure Key Vault (`org-data-kek`) in Sweden Central.
- **Stick encryption & identity:** Per-stick secrets, signed events, boot session binding, and `age` encryption of recordings/screenshots/alert pictures before disk write.
- **Data minimisation:** URL allowlisting on Keeper OS; deterministic integrity checks only; no advertising or cross-organiser data reuse.
