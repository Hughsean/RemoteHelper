use hwlib::motherboard::MotherboardGroup;
use tracing::{info, warn};

fn main() {
    // init tracing
    let _guard = common::logging::tracing_init(None, None, tracing::Level::INFO);
    info!("Starting motherboard test CLI");

    // Initialize driver
    let mut mb_group = MotherboardGroup::new();
    let manager = hwlib::driver::init_driver()
        .and_then(|()| hwlib::driver::get_driver())
        .and_then(|driver| driver.pawn_manager());
    match manager {
        Ok(manager) => {
            mb_group.set_pawn_manager(manager.clone());
            let mut pm = manager.lock().unwrap();
            let diag = hwlib::motherboard::superio::diagnose(&mut pm);
            println!("\n--- SuperIO Diagnostic ---");
            for line in diag {
                println!("  {}", line);
            }
            println!("--- End SuperIO Diagnostic ---\n");

            // Run EC (IsaBridge) diagnostic if available
            let ec_diag = hwlib::motherboard::ec::diagnose_ec(&mut pm);
            println!("\n--- EC (IsaBridge) Diagnostic ---");
            for line in ec_diag {
                println!("  {}", line);
            }
            println!("--- End EC Diagnostic ---\n");
        }
        Err(e) => warn!("Failed to initialize sensor driver: {e}"),
    }

    if let Err(e) = mb_group.detect_motherboards() {
        warn!("Failed to detect motherboards: {}", e);
    }

    if let Err(e) = mb_group.update_all() {
        warn!("Failed to update motherboard sensors: {}", e);
    }

    for mb in mb_group.motherboards() {
        println!("Motherboard: {}", mb.name());
        let sensors = mb.sensors();
        if sensors.is_empty() {
            println!("  Sensors: none detected or driver not available");
        } else {
            for s in sensors {
                match s.value() {
                    Some(v) => println!("  {}: {:.2} {:?}", s.name(), v, s.sensor_type()),
                    None => println!("  {}: no value", s.name()),
                }
            }
        }
    }
}
