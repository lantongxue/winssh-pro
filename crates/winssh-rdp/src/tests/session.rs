#[path = "gfx.rs"]
mod gfx;
#[path = "session/live.rs"]
mod live;
#[path = "session/presentation.rs"]
mod presentation;
use super::*;
use image::{Frame, RgbaImage};
use ironrdp_bulk::{BulkCompressor, CompressionType as BulkCompressionType};
use ironrdp_core::encode_vec;
use ironrdp_pdu::fast_path::{
    EncryptionFlags, FastPathHeader, FastPathUpdatePdu, Fragmentation, UpdateCode,
};
use ironrdp_pdu::pointer::{ColorPointerAttribute, Point16};
use ironrdp_pdu::rdp::headers::{CompressionFlags, ShareControlPdu, ShareDataPdu};
use ironrdp_pdu::surface_commands::{FrameAction, FrameMarkerPdu, SurfaceCommand};
use ironrdp_rdpdr::pdu::RdpdrPdu;
use ironrdp_rdpdr::pdu::efs::{
    Capabilities, CoreCapability, CoreCapabilityKind, VERSION_MINOR_12, VersionAndIdPdu,
    VersionAndIdPduKind,
};

const INITIAL_SHARE_ID: u32 = 0x10000;

fn active_stage() -> ActiveStage {
    ActiveStageBuilder {
        static_channels: Default::default(),
        io_channel_id: 1003,
        user_channel_id: 1001,
        message_channel_id: None,
        share_id: INITIAL_SHARE_ID,
        compression_type: Some(CompressionType::K64),
        enable_server_pointer: true,
        pointer_software_rendering: false,
    }
    .build()
}

fn fastpath_frame(update: FastPathUpdatePdu<'_>) -> Vec<u8> {
    let update = encode_vec(&update).unwrap();
    let mut frame =
        encode_vec(&FastPathHeader::new(EncryptionFlags::empty(), update.len())).unwrap();
    frame.extend(update);
    frame
}

fn uncompressed_frame(code: UpdateCode, data: &[u8]) -> Vec<u8> {
    fastpath_frame(FastPathUpdatePdu {
        fragmentation: Fragmentation::Single,
        update_code: code,
        compression_flags: None,
        compression_type: None,
        data,
    })
}

fn compressed_pointer(sender: &mut BulkCompressor) -> Vec<u8> {
    let data = encode_vec(&ColorPointerAttribute {
        cache_index: 0,
        hot_spot: Point16 { x: 0, y: 0 },
        width: 16,
        height: 16,
        xor_mask: &[0x7f; 16 * 16 * 3],
        and_mask: &[0; 16 * 2],
    })
    .unwrap();
    let (size, flags) = sender.compress(&data).unwrap();
    assert_ne!(flags & ironrdp_bulk::flags::PACKET_COMPRESSED, 0);
    fastpath_frame(FastPathUpdatePdu {
        fragmentation: Fragmentation::Single,
        update_code: UpdateCode::ColorPointer,
        compression_flags: Some(CompressionFlags::from_bits_retain(flags as u8 & 0xe0)),
        compression_type: Some(CompressionType::K64),
        data: sender.compressed_data(size),
    })
}

#[test]
fn frame_acknowledgements_use_the_reactivated_share_id() {
    let mut receiver = active_stage();
    let mut image = DecodedImage::new(PixelFormat::BgrX32, 640, 480);
    let mut tiles = TileCache::default();
    let mut markers = Vec::new();
    for id in [7, 8] {
        markers.extend(
            encode_vec(&SurfaceCommand::FrameMarker(FrameMarkerPdu {
                frame_action: FrameAction::End,
                frame_id: Some(id),
            }))
            .unwrap(),
        );
    }
    // ID 不变、改变、又恢复原值三条路径；一个 FastPath 响应可包含多个确认。
    for share_id in [INITIAL_SHARE_ID, INITIAL_SHARE_ID + 1, INITIAL_SHARE_ID] {
        reactivate_desktop(
            &mut receiver,
            &mut image,
            &mut tiles,
            DesktopSize {
                width: 1920,
                height: 1080,
            },
            share_id,
            true,
        );
        let outputs = process_server_frame(
            &mut receiver,
            &mut image,
            Action::FastPath,
            &uncompressed_frame(UpdateCode::SurfaceCommands, &markers),
            INITIAL_SHARE_ID,
            share_id,
            &mut Prof::default(),
        )
        .unwrap();
        let mut ids = Vec::new();
        for output in outputs {
            if let ActiveStageOutput::ResponseFrame(frame) = output {
                let mut input = ReadCursor::new(&frame);
                while !input.is_empty() {
                    let request = decode_cursor::<X224<mcs::SendDataRequest<'_>>>(&mut input)
                        .unwrap()
                        .0;
                    assert_eq!((request.initiator_id, request.channel_id), (1001, 1003));
                    let header = decode::<ShareControlHeader>(&request.user_data).unwrap();
                    assert_eq!(header.share_id, share_id);
                    let ShareControlPdu::Data(data) = header.share_control_pdu else {
                        panic!("expected share data")
                    };
                    let ShareDataPdu::FrameAcknowledge(ack) = data.share_data_pdu else {
                        panic!("expected frame acknowledgement")
                    };
                    ids.push(ack.frame_id);
                }
            }
        }
        assert_eq!(ids, [7, 8]);
    }
}

fn test_host() -> Host {
    Host {
        id: "test".into(),
        name: "test".into(),
        kind: winssh_domain::host::HostKind::Rdp,
        user: "test".into(),
        hostname: "localhost".into(),
        port: 3389,
        platform: "".into(),
        auth_method: winssh_domain::host::AuthMethod::Password,
        password: "".into(),
        key_content: "".into(),
        key_passphrase: "".into(),
        jump_host_id: None,
        monitor_intervals: Default::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: Default::default(),
        vnc: Default::default(),
        rdp: Default::default(),
        serial: Default::default(),
        easytier: Default::default(),
        s3: Default::default(),
        ftp: Default::default(),
        webdav: Default::default(),
        sftp: Default::default(),
        terminal_scheme: "".into(),
        terminal_font_size: None,
        shell_integration: false,
        favorites: Vec::new(),
    }
}

fn test_connection(desktop: (u16, u16)) -> ConnectionResult {
    use ironrdp_connector::connection_activation::ConnectionActivationFactory;
    let host = test_host();
    let config = connector_config(&host, desktop, &host.rdp);
    ConnectionResult {
        io_channel_id: 1003,
        user_channel_id: 1001,
        message_channel_id: None,
        share_id: INITIAL_SHARE_ID,
        static_channels: Default::default(),
        desktop_size: DesktopSize {
            width: desktop.0,
            height: desktop.1,
        },
        input_flags: ironrdp_pdu::rdp::capability_sets::InputFlags::FASTPATH_INPUT_2,
        enable_server_pointer: true,
        pointer_software_rendering: false,
        refresh_rect_support: false,
        suppress_output_support: false,
        window_support_level: None,
        monitor_layout: None,
        activation_factory: ConnectionActivationFactory::new(config, 1003, 1001),
        compression_type: Some(CompressionType::K64),
    }
}

/// 真正驱动会话循环：重新激活前、握手中、握手后的压缩包共用一本历史。
/// 在 FontMap 之前发新桌面的帧，确认既不丢包，也不会在完成握手时清掉画面。
#[tokio::test]
async fn reactivation_keeps_processing_interleaved_updates() {
    use ironrdp_pdu::rdp::capability_sets::{
        Bitmap, BitmapDrawingFlags, CapabilitySet, DemandActive, ServerDemandActive,
    };
    use ironrdp_pdu::rdp::finalization_messages::FontPdu;
    use ironrdp_pdu::rdp::headers::{ServerDeactivateAll, encode_share_data};
    use ironrdp_pdu::rdp::server_error_info::{
        ErrorInfo, ProtocolIndependentCode, ServerSetErrorInfoPdu,
    };
    use std::borrow::Cow;

    fn server_control(pdu: ShareControlPdu, share_id: u32) -> Vec<u8> {
        let data = encode_vec(&ShareControlHeader {
            share_control_pdu: pdu,
            pdu_source: 1002,
            share_id,
        })
        .unwrap();
        encode_vec(&X224(mcs::SendDataIndication {
            initiator_id: 1002,
            channel_id: 1003,
            user_data: Cow::Owned(data),
        }))
        .unwrap()
    }

    fn server_data(pdu: ShareDataPdu, share_id: u32) -> Vec<u8> {
        let mut data = WriteBuf::new();
        encode_share_data(1002, 1003, share_id, pdu, &mut data).unwrap();
        let request = decode::<X224<mcs::SendDataRequest<'_>>>(data.filled())
            .unwrap()
            .0;
        encode_vec(&X224(mcs::SendDataIndication {
            initiator_id: 1002,
            channel_id: 1003,
            user_data: request.user_data,
        }))
        .unwrap()
    }

    let connection = test_connection((640, 480));
    let (client, server) = tokio::io::duplex(64 * 1024);
    let client: Box<dyn AsyncReadWrite + Unpin + Send + Sync> = Box::new(client);
    let mut server = TokioFramed::new(server);
    let (_inputs, mut input_rx) = mpsc::unbounded_channel();
    let (events_tx, mut events_rx) = frame_channel(|event| matches!(event, RdpOutput::Frame(_)));
    let mut clipboard_rx = None;
    let local = Arc::new(Mutex::new(String::new()));
    let session = session_loop(
        TokioFramed::new(client),
        connection,
        &mut input_rx,
        &mut clipboard_rx,
        &events_tx,
        local,
    );
    let peer = async move {
        let mut compressor = BulkCompressor::new(BulkCompressionType::Rdp5);
        server
            .write_all(&compressed_pointer(&mut compressor))
            .await
            .unwrap();
        server
            .write_all(&server_control(
                ShareControlPdu::ServerDeactivateAll(ServerDeactivateAll),
                INITIAL_SHARE_ID,
            ))
            .await
            .unwrap();
        // 即使夹在 DeactivateAll 与 DemandActive 中间，也不能用 read_by_hint 丢掉。
        server
            .write_all(&compressed_pointer(&mut compressor))
            .await
            .unwrap();
        let new_share_id = INITIAL_SHARE_ID + 1;
        server
            .write_all(&server_control(
                ShareControlPdu::ServerDemandActive(ServerDemandActive {
                    pdu: DemandActive {
                        source_descriptor: "test".into(),
                        capability_sets: vec![CapabilitySet::Bitmap(Bitmap {
                            pref_bits_per_pix: 32,
                            desktop_width: 1920,
                            desktop_height: 1080,
                            desktop_resize_flag: true,
                            drawing_flags: BitmapDrawingFlags::empty(),
                        })],
                    },
                }),
                new_share_id,
            ))
            .await
            .unwrap();
        // ConfirmActive、Synchronize、Control×2、FontList。
        for _ in 0..5 {
            let (action, _) = server.read_pdu().await.unwrap();
            assert_eq!(action, Action::X224);
        }
        server
            .write_all(&compressed_pointer(&mut compressor))
            .await
            .unwrap();
        let marker = encode_vec(&SurfaceCommand::FrameMarker(FrameMarkerPdu {
            frame_action: FrameAction::End,
            frame_id: Some(9),
        }))
        .unwrap();
        let marker = [presentation::row(0, 42), marker].concat();
        server
            .write_all(&uncompressed_frame(UpdateCode::SurfaceCommands, &marker))
            .await
            .unwrap();
        let (_, ack) = server.read_pdu().await.unwrap();
        let ack = decode::<X224<mcs::SendDataRequest<'_>>>(&ack).unwrap().0;
        assert_eq!(
            decode::<ShareControlHeader>(&ack.user_data)
                .unwrap()
                .share_id,
            new_share_id
        );

        server
            .write_all(&server_data(
                ShareDataPdu::FontMap(FontPdu::default()),
                new_share_id,
            ))
            .await
            .unwrap();
        server
            .write_all(&compressed_pointer(&mut compressor))
            .await
            .unwrap();
        server
            .write_all(&server_data(
                ShareDataPdu::ServerSetErrorInfo(ServerSetErrorInfoPdu(
                    ErrorInfo::ProtocolIndependentCode(ProtocolIndependentCode::LogoffByUser),
                )),
                new_share_id,
            ))
            .await
            .unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(session, peer)
    })
    .await
    .expect("reactivation stalled");
    result.expect("session must last until the server's explicit disconnect");
    let mut pointers = 0;
    let mut frames = 0;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            RdpOutput::Cursor(RemoteCursor::Shape(pointer)) => {
                assert_eq!((pointer.width(), pointer.height()), (16, 16));
                pointers += 1;
            }
            RdpOutput::Frame(image) => {
                assert_eq!(image.size(), (1920, 1080));
                frames += 1;
            }
            _ => {}
        }
    }
    assert_eq!(pointers, 4);
    assert_eq!(frames, 1);
}

/// `audio` 那档就是 `enable_audio_playback` 那面旗：关档时必须落
/// `INFO_NOAUDIOPLAYBACK`，服务器才不会往没人接的通道推声音。
#[test]
fn audio_setting_drives_the_playback_flag() {
    let host = Host {
        id: "test".into(),
        name: "test".into(),
        kind: winssh_domain::host::HostKind::Rdp,
        user: "test".into(),
        hostname: "localhost".into(),
        port: 3389,
        platform: "".into(),
        auth_method: winssh_domain::host::AuthMethod::Password,
        password: "".into(),
        key_content: "".into(),
        key_passphrase: "".into(),
        jump_host_id: None,
        monitor_intervals: Default::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: Default::default(),
        vnc: Default::default(),
        rdp: RdpSettings {
            audio: true,
            ..Default::default()
        },
        serial: Default::default(),
        easytier: Default::default(),
        s3: Default::default(),
        ftp: Default::default(),
        webdav: Default::default(),
        sftp: Default::default(),
        terminal_scheme: "".into(),
        terminal_font_size: None,
        shell_integration: false,
        favorites: Vec::new(),
    };
    let config = connector_config(&host, (800, 600), &host.rdp);
    assert!(config.enable_audio_playback);
    // 麦克风重定向没做，恒关。
    assert!(!config.enable_audio_capture);

    let muted = Host {
        rdp: RdpSettings {
            audio: false,
            ..Default::default()
        },
        ..host
    };
    assert!(!connector_config(&muted, (800, 600), &muted.rdp).enable_audio_playback);
}

/// 声音那档要连 RDPDR 一起挂。
#[test]
fn audio_channels_bring_the_device_redirection_channel_along() {
    let host = test_host();
    let config = connector_config(&host, (800, 600), &host.rdp);
    let mut connector = ClientConnector::new(config, "127.0.0.1:0".parse().unwrap());
    let _drdynvc = attach_audio(&mut connector, DrdynvcClient::new(), client_name(&host));

    assert!(connector.static_channels.get_by_type::<Rdpsnd>().is_some());
    // 事故："远程桌面没有声音"。Windows 是经 RDPDR 给会话建"远程音频"设备
    // 的：只报 rdpsnd 不报 rdpdr，服务器不开 AUDIO_PLAYBACK_DVC、也不在静态
    // 通道上发格式表，三条声音通道一个字节都收不到。这条断言掉了就是它回来了。
    assert!(
        connector
            .static_channels
            .get_by_channel_name(&Rdpdr::NAME)
            .is_some()
    );
}

fn encoded_rdpdr_server_announce(client_id: u32) -> Vec<u8> {
    encode_vec(&RdpdrPdu::VersionAndIdPdu(VersionAndIdPdu {
        version_major: 1,
        version_minor: VERSION_MINOR_12,
        client_id,
        kind: VersionAndIdPduKind::ServerAnnounceRequest,
    }))
    .expect("encode RDPDR server announce")
}

fn encoded_rdpdr_client_id_confirm(client_id: u32) -> Vec<u8> {
    encode_vec(&RdpdrPdu::VersionAndIdPdu(VersionAndIdPdu {
        version_major: 1,
        version_minor: VERSION_MINOR_12,
        client_id,
        kind: VersionAndIdPduKind::ServerClientIdConfirm,
    }))
    .expect("encode RDPDR client ID confirm")
}

fn encoded_rdpdr_server_capability() -> Vec<u8> {
    encode_vec(&RdpdrPdu::CoreCapability(CoreCapability {
        capabilities: Capabilities::new().clone_inner(),
        kind: CoreCapabilityKind::ServerCoreCapabilityRequest,
    }))
    .expect("encode RDPDR server capability request")
}

#[test]
fn rdpdr_client_id_mismatch_does_not_disconnect_the_desktop_session() {
    let mut rdpdr = TolerantRdpdr::new("test".into());
    rdpdr
        .process(&encoded_rdpdr_server_announce(0x1234))
        .expect("process RDPDR server announce");

    // Some Windows RDP servers confirm a different ID while bringing up the
    // remote audio device. The empty RDPDR backend has no state to recover.
    assert!(
        rdpdr
            .process(&encoded_rdpdr_client_id_confirm(0x5678))
            .expect("ignore the known RDPDR client ID mismatch")
            .is_empty()
    );
}

#[test]
fn rdpdr_duplicate_server_capability_does_not_disconnect_the_desktop_session() {
    let mut rdpdr = TolerantRdpdr::new("test".into());
    let capability = encoded_rdpdr_server_capability();
    assert_eq!(
        rdpdr
            .process(&capability)
            .expect("process the first RDPDR server capability request")
            .len(),
        1
    );

    // The first response was already sent. A repeated request is a harmless
    // server-side retransmission for this empty device-redirection backend.
    assert!(
        rdpdr
            .process(&capability)
            .expect("ignore the duplicate RDPDR server capability request")
            .is_empty()
    );
}

#[test]
fn rdpdr_unrelated_protocol_errors_still_disconnect_the_channel() {
    let mut rdpdr = TolerantRdpdr::new("test".into());

    assert!(rdpdr.process(&[]).is_err());
}

/// 主机没起名时报应用名，不报空串（空的客户端名在服务器的会话列表里是一行空白）。
#[test]
fn client_name_falls_back_to_the_application_name() {
    let named = test_host();
    assert_eq!(client_name(&named), "test");

    let unnamed = Host {
        name: "".into(),
        ..named
    };
    assert_eq!(client_name(&unnamed), "WinSSH-Pro");
}

#[test]
fn local_rdp_login_leaves_the_domain_empty() {
    assert_eq!(
        normalize_rdp_login("  Administrator  ", "  "),
        RdpLogin {
            username: "Administrator".into(),
            domain: None,
        }
    );
}

#[test]
fn qualified_down_level_rdp_login_is_not_requalified() {
    // A DOMAIN\\user value must reach SSPI as one qualified username. Supplying
    // the separate domain as well makes `Username::new` reject the mixed format.
    assert_eq!(
        normalize_rdp_login("DOMAIN\\user", "OTHER"),
        RdpLogin {
            username: "DOMAIN\\user".into(),
            domain: None,
        }
    );
}

#[test]
fn upn_rdp_login_is_not_converted_to_a_down_level_name() {
    // `user@example.com` is a UPN. Passing a separate domain would turn it into
    // `DOMAIN\\user@example.com`, which is a different Windows account name.
    assert_eq!(
        normalize_rdp_login("user@example.com", "DOMAIN"),
        RdpLogin {
            username: "user@example.com".into(),
            domain: None,
        }
    );
}

#[test]
fn bare_rdp_login_uses_the_explicit_domain() {
    assert_eq!(
        normalize_rdp_login("user", "  DOMAIN  "),
        RdpLogin {
            username: "user".into(),
            domain: Some("DOMAIN".into()),
        }
    );
}

#[test]
fn credssp_logon_failure_is_classified_as_a_user_actionable_error() {
    let error = ConnectorError::new(
        "CredSSP",
        ConnectorErrorKind::Credssp(sspi::Error::new_with_nstatus(
            sspi::ErrorKind::InvalidToken,
            "CredSSP server returned an error status",
            sspi::credssp::NStatusCode::LOGON_FAILURE,
        )),
    );

    let message = connect_error(error).to_string();

    // STATUS_LOGON_FAILURE is the server's generic bad-credentials/account-policy
    // response.  The UI should tell the user what to check instead of exposing
    // only the nested SSPI parser error.
    assert!(message.contains("RDP"));
    assert!(message.contains("username"));
    assert!(message.contains("password"));
}
