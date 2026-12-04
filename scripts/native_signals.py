"""Let a native catalog's Signals receive and show telemetry.

The hosted and Standalone profiles run Signals beside a private OpenTelemetry
collector that writes OTLP to ClickHouse, and give Signals a ClickStack operator
so Studio can provision telemetry sources. A native catalog gets the same: the
collector that the Signals archive carries, Signals' collector and ClickStack
provisioning settings, and an installer step that creates the ClickStack operator
with a password the installation generates for itself.
"""
from pathlib import Path
import tarfile

COLLECTOR = 'bin/signals-collector'
COLLECTOR_CONFIG = 'share/signals-collector.yaml'
SERVICE = 'signals-collector'
PORT = 17426
OPERATOR_SCRIPT = 'config/clickstack-operator.cjs'
OPERATOR_MARKER = 'config/clickstack-operator.done'
OPERATOR_EMAIL = 'signals@clickstack.localhost'
# The installer generates the identity on first install and keeps it in its own
# state; the fixed prefix adds the upper case letter, digit and symbol ClickStack
# requires (its symbols do not include the identity's hyphen).
OPERATOR_PASSWORD = 'Signals1.{uuid:clickstack-operator}'
REQUIRED = ('signals', 'clickhouse', 'clickstack-api', 'clickstack')
CLICKHOUSE_CONFIG = 'config/clickhouse.xml'
# Signals creates a restricted reader per telemetry scope with SQL. ClickHouse keeps
# such users only in a writable access directory, which the server image hosted
# runs has by default and the native configuration did not.
ACCESS = '<access_control_path>{state}/data/clickhouse/access/</access_control_path>'


def free_port(services):
    used = {port for name, service in services.items() if name != SERVICE
            for port in (service.get('ports') or {}).values()}
    current = ((services.get(SERVICE) or {}).get('ports') or {}).get('http')
    for port in ([current] if current else []) + list(range(PORT, PORT + 100)):
        if port not in used:
            return port
    raise ValueError('no free local port for the Signals collector')


def member(source, path):
    """The bytes of one file of a component, from its payload directory or its archive; None when absent."""
    source = Path(source)
    if source.is_dir():
        file = source / path
        return file.read_bytes() if file.is_file() else None
    if not source.is_file():
        return None
    with tarfile.open(source) as bundle:
        for item in bundle.getmembers():
            if item.isfile() and item.name.removeprefix('./') == path:
                return bundle.extractfile(item).read()
    return None


def helper_stops_collector(helper):
    """True when a System CLI build stops the collector with the rest of Signals telemetry.

    The collector exits while ClickHouse is off, and a new local install starts with
    Signals telemetry off. An installation runs its catalog with that catalog's own
    CLI, so the collector is added only when that CLI names it as a telemetry service.
    """
    return SERVICE.encode() in helper


def ready(signals, helper):
    """Whether Signals (a payload directory or archive) carries the collector and its
    configuration, and the System CLI (likewise) stops the collector with telemetry."""
    binary = member(helper, 'bin/system')
    return (all(member(signals, path) is not None for path in (COLLECTOR, COLLECTOR_CONFIG))
            and binary is not None and helper_stops_collector(binary))


def components_ready(components):
    """For a producer that holds every component payload by name."""
    return ready(Path(components) / 'signals', Path(components) / 'system-helper')


def configure_catalog(catalog, has_collector):
    """Add the collector and Signals' ingestion settings. A Signals archive without
    the collector, or a catalog without ClickHouse and ClickStack, is left as it is."""
    if not has_collector:
        return catalog
    services = catalog['profile']['services']
    if any(name not in services for name in REQUIRED):
        return catalog
    signals, clickstack = services['signals'], services['clickstack-api']
    collector = {
        'artifact': signals['artifact'], 'role': 'service', 'executable': COLLECTOR,
        'arguments': ['--config', '{artifact}/' + COLLECTOR_CONFIG],
        'environment': {
            'SIGNALS_COLLECTOR_ENDPOINT': '127.0.0.1:{port:http}',
            'SIGNALS_COLLECTOR_STORAGE': '{state}/data/signals-collector',
            'CLICKHOUSE_ENDPOINT': 'tcp://127.0.0.1:{port:clickhouse/tcp}',
            'CLICKHOUSE_USER': 'default',
            'CLICKHOUSE_PASSWORD': '',
        },
        'inheritEnvironment': [], 'ports': {'http': free_port(services)},
        'stateDirectories': ['data/signals-collector'],
    }
    if 'LD_LIBRARY_PATH' in signals.get('environment', {}):
        collector['environment']['LD_LIBRARY_PATH'] = signals['environment']['LD_LIBRARY_PATH']
    services[SERVICE] = collector
    origin = 'http://127.0.0.1:{port:clickstack-api/http}'
    signals['environment'].update({
        'OTLP_COLLECTOR_URL': 'http://127.0.0.1:{port:signals-collector/http}',
        'CLICKSTACK_PROVISIONING_JSON': (
            '{"origin":"' + origin + '","email":"' + OPERATOR_EMAIL + '","password":"' + OPERATOR_PASSWORD
            + '","clickhouse_host":"http://127.0.0.1:{port:clickhouse/http}"}'),
    })
    operator = {'CLICKSTACK_ORIGIN': origin, 'CLICKSTACK_OPERATOR_EMAIL': OPERATOR_EMAIL,
                'CLICKSTACK_OPERATOR_PASSWORD': OPERATOR_PASSWORD}
    if 'LD_LIBRARY_PATH' in clickstack.get('environment', {}):
        operator['LD_LIBRARY_PATH'] = clickstack['environment']['LD_LIBRARY_PATH']
    for item in catalog.get('files', []):
        if item.get('path') == CLICKHOUSE_CONFIG and ACCESS not in item['content']:
            item['content'] = item['content'].replace('</clickhouse>', ACCESS + '</clickhouse>', 1)
            # The file is rendered only from the catalog, so an update may replace it.
            item['overwrite'] = True
    script = Path(__file__).with_name('native-clickstack-operator.cjs').read_text()
    catalog['files'] = [item for item in catalog.get('files', []) if item.get('path') != OPERATOR_SCRIPT] + [
        {'path': OPERATOR_SCRIPT, 'content': script, 'overwrite': True}]
    catalog['initialise'] = [item for item in catalog.get('initialise', [])
                             if item.get('unlessExists') != OPERATOR_MARKER] + [
        # On the ClickStack web service: it starts right after the ClickStack API and,
        # like it, only while Signals telemetry is on.
        {'service': 'clickstack', 'artifact': clickstack['artifact'], 'executable': clickstack['executable'],
         'arguments': ['{state}/' + OPERATOR_SCRIPT], 'environment': operator, 'unlessExists': OPERATOR_MARKER}]
    order = [name for name in catalog['order'] if name != SERVICE]
    position = order.index('signals')
    catalog['order'] = order[:position] + [SERVICE] + order[position:]
    catalog['readiness'][SERVICE] = {'tcpPort': 'http'}
    return catalog
