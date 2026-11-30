def test_demo_plc(plc):
    """the controller identity and tag list scope: checks that hold on any Logix controller"""
    info = plc.info
    assert info['vendor'] and isinstance(info['vendor'], str)
    assert info['product_type'] == 'Programmable Logic Controller'
    assert isinstance(info['product_code'], int)
    assert isinstance(info['serial'], str) and len(info['serial']) == 8
    int(info['serial'], 16)  # hex
    assert info['product_name'] and isinstance(info['product_name'], str)
    assert info['revision'].keys() == {'major', 'minor'}
    assert all(isinstance(v, int) for v in info['revision'].values())
    assert isinstance(info['keyswitch'], str)
    assert info['name'] and isinstance(info['name'], str)
    assert 'status' in info
    for key in ('programs', 'tasks', 'modules'):
        assert isinstance(info[key], dict)
    assert info['tasks'], 'a controller has at least one task'
    assert all(isinstance(task['instance_id'], int) for task in info['tasks'].values())


def test_get_time(plc):
    time = plc.get_plc_time()
    assert time
    assert time.value['string'] == time.value['datetime'].strftime('%A, %B %d, %Y %I:%M:%S%p')


def test_set_time(plc):
    assert plc.set_plc_time()


def test_discover():
    from ciplink import CIPDriver
    devices = CIPDriver.discover()

    for device in devices:
        assert 'ip_address' in device
        assert 'vendor' in device
        assert 'product_type' in device
        assert 'product_code' in device
        assert 'revision' in device


def test_tags_json_serialization(plc):
    import json
    assert isinstance(json.dumps(plc.tags_json), str)

