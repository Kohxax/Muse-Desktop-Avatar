use std::{
    error::Error,
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::{
    Devices::{
        Bluetooth::{
            Advertisement::{
                BluetoothLEAdvertisementPublisher as Publisher,
                BluetoothLEAdvertisementPublisherStatus as PublisherStatus,
                BluetoothLEManufacturerData,
            },
            BluetoothAdapter, BluetoothError,
            GenericAttributeProfile::{
                GattCharacteristicProperties as Properties, GattLocalCharacteristic,
                GattLocalCharacteristicParameters, GattProtectionLevel, GattServiceProvider,
                GattServiceProviderAdvertisementStatus as Status,
                GattServiceProviderAdvertisementStatusChangedEventArgs as Change,
                GattServiceProviderAdvertisingParameters,
            },
        },
        Radios::RadioState,
    },
    Foundation::TypedEventHandler,
    Storage::Streams::DataWriter,
    core::GUID,
};

// Muse Gadget SDK, linux/src/musegadget/ble_server.py
const SERVICE: GUID = GUID::from_u128(0x7fdd3d1c_38ea_46cf_8b46_314ecf5f240c);
const RX: GUID = GUID::from_u128(0x4d593029_28a2_4a6e_a1f0_3c2d5e8f9b01);
const TX: GUID = GUID::from_u128(0xd75dc4ca_7b2b_4e9c_8f0a_1d2e3f4a5b6c);

pub struct Peripheral {
    provider: GattServiceProvider,
    _rx: GattLocalCharacteristic,
    _tx: GattLocalCharacteristic,
}

pub fn prepare() -> Result<Peripheral, Box<dyn Error>> {
    let adapter = BluetoothAdapter::GetDefaultAsync()?.get()?;
    if !adapter.IsLowEnergySupported()? || !adapter.IsPeripheralRoleSupported()? {
        return Err("BLE ペリフェラル対応のアダプターが必要です。".into());
    }
    if adapter.GetRadioAsync()?.get()?.State()? != RadioState::On {
        return Err("Windows の Bluetooth をオンにしてください。".into());
    }

    let result = GattServiceProvider::CreateAsync(SERVICE)?.get()?;
    let status = result.Error()?;
    if status != BluetoothError::Success {
        return Err(format!("GATT サービスを作成できません。{status:?}").into());
    }
    let provider = result.ServiceProvider()?;
    let service = provider.Service()?;
    let create =
        |name: &str, uuid, properties| -> Result<GattLocalCharacteristic, Box<dyn Error>> {
            let params = GattLocalCharacteristicParameters::new()?;
            params.SetCharacteristicProperties(properties)?;
            params.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
            params.SetWriteProtectionLevel(GattProtectionLevel::Plain)?;
            let result = service.CreateCharacteristicAsync(uuid, &params)?.get()?;
            let status = result.Error()?;
            if status != BluetoothError::Success {
                return Err(format!("{name} 特性を作成できません。{status:?}").into());
            }
            Ok(result.Characteristic()?)
        };
    let rx = create(
        "RX",
        RX,
        Properties::Write | Properties::WriteWithoutResponse,
    )?;
    let tx = create("TX", TX, Properties::Read | Properties::Notify)?;
    Ok(Peripheral {
        provider,
        _rx: rx,
        _tx: tx,
    })
}

// Discovery only. No registration credentials are accepted by this mode.
pub fn advertise(peripheral: &Peripheral) -> Result<(), Box<dyn Error>> {
    let provider = &peripheral.provider;
    let params = GattServiceProviderAdvertisingParameters::new()?;
    params.SetIsDiscoverable(true)?;
    params.SetIsConnectable(true)?;
    let (send, recv) = mpsc::channel();
    let token = provider.AdvertisementStatusChanged(&TypedEventHandler::<
        GattServiceProvider,
        Change,
    >::new(move |_, args| {
        if let Some(args) = args {
            let _ = send.send((args.Status()?, args.Error()?));
        }
        Ok(())
    }))?;
    // ble_server.py advertises company 0xffff with a zero byte while unpaired.
    // Windows schedules manufacturer data separately from the GATT service.
    let publisher = Publisher::new()?;
    let data = DataWriter::new()?;
    data.WriteByte(0)?;
    let flag = BluetoothLEManufacturerData::Create(0xffff, &data.DetachBuffer()?)?;
    publisher
        .Advertisement()?
        .ManufacturerData()?
        .Append(&flag)?;
    provider.StartAdvertisingWithParameters(&params)?;
    let result = wait_for_discovery(recv, &publisher);
    let stop_flag = publisher.Stop();
    let stop = provider.StopAdvertising();
    provider.RemoveAdvertisementStatusChanged(token)?;
    stop?;
    stop_flag?;
    result
}

fn wait_for_discovery(
    recv: mpsc::Receiver<(Status, BluetoothError)>,
    publisher: &Publisher,
) -> Result<(), Box<dyn Error>> {
    let mut deadline = Instant::now() + Duration::from_secs(5);
    let mut started = false;
    loop {
        let (status, error) =
            match recv.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) if started => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err("BLE 広告を開始できませんでした。".into());
                }
                Err(e) => return Err(e.into()),
            };
        match status {
            Status::Started if !started => {
                publisher.Start()?;
                while publisher.Status()? != PublisherStatus::Started {
                    if publisher.Status()? == PublisherStatus::Aborted || Instant::now() >= deadline
                    {
                        return Err(format!(
                            "未登録フラグの広告を開始できません。{:?}",
                            publisher.Status()?
                        )
                        .into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                println!(
                    "60 秒間、Muse アプリの検出一覧に PC が表示されるか確認できます。登録はまだできません。"
                );
                started = true;
                deadline = Instant::now() + Duration::from_secs(60);
            }
            Status::StartedWithoutAllAdvertisementData => {
                return Err("広告データの一部を送信できませんでした。".into());
            }
            // Windows can report Aborted/Success just before the first Started event.
            Status::Aborted if !started && error == BluetoothError::Success => continue,
            Status::Aborted | Status::Stopped => {
                return Err(format!("Windows が BLE 広告を停止しました。{error:?}").into());
            }
            _ => continue,
        }
    }
}
