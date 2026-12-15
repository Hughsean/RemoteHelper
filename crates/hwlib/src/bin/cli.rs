use clap::Parser;
use hwlib::core::Hardware;
use hwlib::cpu::CpuGroup;
use hwlib::motherboard::MotherboardGroup;
use tracing::{Level, info, warn};

#[derive(Parser)]
#[command(name = "lhm-cli")]
#[command(about = "A command line tool for LibreHardwareMonitor")]
struct Args {
    /// Run once and exit
    #[arg(short, long)]
    once: bool,

    /// Verbose output
    #[arg(short, long)]
    verbose: bool,

    /// Skip driver initialization (software-only mode)
    #[arg(long)]
    no_driver: bool,
}

fn check_admin_rights() -> bool {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }

        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned_length = 0;

        let result = GetTokenInformation(
            token,
            TokenElevation,
            std::ptr::from_mut(&mut elevation).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned_length,
        );
        CloseHandle(token);
        result != 0 && elevation.TokenIsElevated != 0
    }
}

fn print_sensors(device: &dyn Hardware) {
    let sensors = device.sensors();
    if sensors.is_empty() {
        return;
    }
    println!("  Sensors:");
    for sensor in sensors {
        match sensor.value() {
            Some(value) => println!(
                "    {}: {:.2} {:?}",
                sensor.name(),
                value,
                sensor.sensor_type()
            ),
            None => println!("    {}: No value available", sensor.name()),
        }
    }
}

fn update_cpus(group: &mut CpuGroup, driver_loaded: bool) {
    if let Err(e) = group.update_all() {
        warn!("Failed to update CPU sensors: {e}");
    }
    // Package power is computed from the difference between two energy samples.
    if driver_loaded {
        std::thread::sleep(std::time::Duration::from_millis(250));
        if let Err(e) = group.update_all() {
            warn!("Failed to update CPU sensors (second sample): {e}");
        }
    }
}

fn main() {
    let args = Args::parse();

    let level = if args.verbose {
        Level::TRACE
    } else {
        Level::INFO
    };
    let _guard = common::logging::tracing_init(None, None, level);

    info!("Starting LibreHardwareMonitor CLI");

    // Check admin rights
    if !args.no_driver && !check_admin_rights() {
        warn!("Not running with administrator privileges. Hardware access will be limited.");
        println!("Warning: This program requires administrator privileges for hardware access.");
        println!("Please run as administrator or use --no-driver for software-only mode.");
        println!("Current capabilities without driver:");
        println!("  ✓ CPU vendor/model identification");
        println!("  ✗ Temperature sensors");
        println!("  ✗ Voltage sensors");
        println!("  ✗ Fan sensors");
        println!();
    }

    // Initialize driver
    let driver_opt = if args.no_driver {
        info!("Driver initialization skipped (--no-driver)");
        None
    } else {
        hwlib::driver::init_driver()
            .and_then(|()| hwlib::driver::get_driver())
            .inspect_err(|e| warn!("Failed to initialize driver: {e}"))
            .ok()
    };

    // Initialize hardware groups
    let mut cpu_group = CpuGroup::new();
    let mut motherboard_group = MotherboardGroup::new();

    // Detect CPUs
    if let Err(e) = cpu_group.detect_cpus() {
        warn!("Failed to detect CPUs: {}", e);
    }

    // Set pawn manager if driver is available
    if let Some(driver) = driver_opt
        && let Ok(pm) = driver.pawn_manager()
    {
        cpu_group.set_pawn_manager(pm.clone());
        motherboard_group.set_pawn_manager(pm.clone());
    }

    // Detect motherboards
    if let Err(e) = motherboard_group.detect_motherboards() {
        warn!("Failed to detect motherboards: {}", e);
    }

    info!("Hardware groups initialized");

    if args.once {
        println!("Scanning hardware...");
    } else {
        println!("Starting continuous monitoring... Press Ctrl+C to stop");
    }

    println!("\n=== CPU Information ===");
    let cpuid = raw_cpuid::CpuId::new();
    if let Some(vendor) = cpuid.get_vendor_info() {
        println!("CPU Vendor: {}", vendor.as_str());
    }
    if let Some(info) = cpuid.get_feature_info() {
        println!("Family: {:#x}", info.family_id());
        println!("Model: {:#x}", info.model_id());
        println!("Stepping: {:#x}", info.stepping_id());
    }

    let driver_loaded = driver_opt.is_some();
    loop {
        if !cpu_group.cpus().is_empty() {
            update_cpus(&mut cpu_group, driver_loaded);
        }
        if !args.once {
            print!("\x1B[2J\x1B[1;1H");
            println!(
                "=== CPU Sensors (Updated: {:?}) ===",
                std::time::SystemTime::now()
            );
        } else if !cpu_group.cpus().is_empty() {
            println!("\n=== Detected CPUs ===");
        }
        for (index, cpu) in cpu_group.cpus().iter().enumerate() {
            println!("CPU {index}: {}", cpu.name());
            if driver_loaded {
                print_sensors(cpu.as_ref());
            } else {
                println!("  Sensors: Driver not available");
            }
        }

        if !motherboard_group.motherboards().is_empty() {
            println!("\n=== Detected Motherboards ===");
            if driver_loaded && let Err(e) = motherboard_group.update_all() {
                warn!("Failed to update motherboard sensors: {e}");
            }
            for (index, board) in motherboard_group.motherboards().iter().enumerate() {
                println!("Motherboard {index}: {}", board.name());
                if driver_loaded {
                    print_sensors(board.as_ref());
                } else {
                    println!("  Sensors: Driver not available");
                }
            }
        }

        println!("\n=== Hardware Sensors ===");
        if driver_loaded {
            println!("Driver loaded: Hardware sensor access enabled");
        } else {
            println!("Driver not loaded: Hardware sensor access disabled");
            if !args.no_driver {
                println!("Run with administrator privileges to enable hardware sensors");
            }
        }
        if args.once {
            println!("\nHardware scan complete!");
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}
